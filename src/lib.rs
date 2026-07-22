#![no_std]
#![no_main]

extern crate alloc;

pub mod serial;
pub mod mem;
pub mod gdt;
pub mod idt;
pub mod pic;
pub mod syscall;
pub mod memory;
pub mod process;
pub mod ide;
pub mod ext4;
pub mod vfs;
pub mod elf;
pub mod fs_ipc;
pub mod pci;
pub mod virtio_net;
pub mod net;

use core::panic::PanicInfo;

#[unsafe(no_mangle)]
pub extern "C" fn rust_eh_personality() {}

#[unsafe(no_mangle)]
pub extern "C" fn _Unwind_Resume() {}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_main(magic: u32, multiboot_info_ptr: usize) -> ! {
    // Initialize serial port first so we can output debugging information
    serial::init_serial();
    serial::clear_vga();

    // Multiboot1 info struct: flags at offset 0, cmdline ptr at offset 16.
    // Bit 2 of flags means the cmdline field is valid.
    unsafe {
        let flags = *(multiboot_info_ptr as *const u32);
        if flags & 0x4 != 0 {
            let cmdline_ptr = *((multiboot_info_ptr + 16) as *const u32) as usize;
            let mut len = 0;
            while *((cmdline_ptr + len) as *const u8) != 0 && len < 256 {
                len += 1;
            }
            let cmdline = core::slice::from_raw_parts(cmdline_ptr as *const u8, len);
            if cmdline.windows(7).any(|w| w == b"verbose") {
                serial::set_verbose(true);
            }
        }
    }

    serial::write_serial_str("------------------------------------------------\n");
    serial::write_serial_str("Toy Monolithic Kernel booting...\n");
    serial::write_serial_str("Multiboot Magic: ");
    serial::write_hex(magic as u64);
    serial::write_serial_str("\n");
    serial::write_serial_str("Multiboot Info Struct Pointer: ");
    serial::write_hex(multiboot_info_ptr as u64);
    serial::write_serial_str("\n");
    serial::write_serial_str("Hello from Rust Monolithic Kernel over Serial!\n");

    // Initialize GDT and TSS
    serial::write_serial_str("Initializing GDT & TSS...\n");
    gdt::init_gdt();

    // Initialize IDT
    serial::write_serial_str("Initializing IDT...\n");
    idt::init_idt();

    // Initialize PIC
    serial::write_serial_str("Initializing PIC (remapping IRQs)...\n");
    pic::init_pic();

    // Initialize PCI + virtio-net (polling-based, best-effort)
    serial::write_serial_str("Scanning PCI bus...\n");
    unsafe { pci::pci_enumerate(); }
    if virtio_net::init() {
        serial::write_serial_str("virtio-net initialized.\n");
        if net::init() {
            serial::write_serial_str("smoltcp interface up.\n");
        }
    } else {
        serial::write_serial_str("No virtio-net device found - continuing without networking.\n");
    }

    // Initialize Ext4 filesystem
    serial::write_serial_str("Initializing Ext4 Filesystem...\n");
    ext4::Ext4::init();

    // Initialize Scheduler (needed before spawning anything below)
    serial::write_serial_str("Initializing Scheduler & Multitasking...\n");
    process::init_scheduler();

    // Load and spawn the userspace ext2 translator (src/fs_ipc.rs,
    // userspace/ext2_translator.c) first, before /sbin/init - it has to
    // exist and start servicing requests before anything else tries to
    // read/write real files through it. Bootstrapped via the same
    // in-kernel read-only ext4.rs path init used to use exclusively
    // (chicken-and-egg: the translator's own binary has to be readable
    // before the translator exists to read it). Optional: if it's
    // missing or fails to load, the kernel falls back to the old
    // read-only-in-kernel behavior (src/vfs.rs checks
    // fs_ipc::translator_registered() before routing through it).
    serial::write_serial_str("Loading /sbin/ext2_translator...\n");
    if let Some(file) = vfs::vfs_open("/sbin/ext2_translator") {
        let fs = ext4::get_fs();
        let inode = fs.read_inode(file.inode_num);
        let translator_bytes = fs.read_file(&inode);
        let argv = alloc::vec![alloc::string::String::from("/sbin/ext2_translator")];
        let envp = alloc::vec![];
        if let Some((pml4, entry_point, user_rsp)) = elf::load_elf(&translator_bytes, &argv, &envp) {
            process::spawn_user(pml4, entry_point, user_rsp);
            serial::write_serial_str("ext2_translator spawned.\n");
        } else {
            serial::write_serial_str("WARNING: failed to parse /sbin/ext2_translator ELF - continuing read-only.\n");
        }
    } else {
        serial::write_serial_str("No /sbin/ext2_translator on disk - continuing read-only.\n");
    }

    // Load /sbin/init from VFS
    serial::write_serial_str("Loading /sbin/init...\n");
    if let Some(file) = vfs::vfs_open("/sbin/init") {
        let fs = ext4::get_fs();
        let inode = fs.read_inode(file.inode_num);
        let init_bytes = fs.read_file(&inode);
        
        serial::write_serial_str("Loaded /sbin/init bytes (size: ");
        serial::write_hex(init_bytes.len() as u64);
        serial::write_serial_str(")\nParsing ELF and preparing user process...\n");
        
        let argv = alloc::vec![alloc::string::String::from("/sbin/init")];
        let envp = alloc::vec![];
        if let Some((pml4, entry_point, user_rsp)) = elf::load_elf(&init_bytes, &argv, &envp) {
            serial::write_serial_str("ELF loaded successfully!\n");
            serial::write_serial_str("  Entry Point: ");
            serial::write_hex(entry_point as u64);
            serial::write_serial_str("\n  User RSP:    ");
            serial::write_hex(user_rsp as u64);
            serial::write_serial_str("\n");

            // Spawn the loaded user init process
            process::spawn_user(pml4, entry_point, user_rsp);
        } else {
            panic!("Failed to load /sbin/init ELF");
        }
    } else {
        panic!("/sbin/init not found on ext4 filesystem!");
    }

    // Enable CPU Interrupts
    serial::write_serial_str("Enabling CPU Interrupts...\n");
    unsafe {
        core::arch::asm!("sti");
    }
    serial::write_serial_str("Interrupts are now enabled! Yielding to user space init...\n");
    serial::write_serial_str("------------------------------------------------\n");

    // Yield to let spawned init process run
    process::schedule();

    // In case we return here, loop
    loop {
        unsafe {
            core::arch::asm!("hlt");
        }
    }
}

struct SerialWriter;

impl core::fmt::Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        serial::write_serial_str(s);
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    serial::write_serial_str("\nKERNEL PANIC!\n");
    if let Some(loc) = info.location() {
        serial::write_serial_str("Location: ");
        serial::write_serial_str(loc.file());
        serial::write_serial_str(":");
        serial::write_hex(loc.line() as u64);
        serial::write_serial_str("\n");
    }
    
    serial::write_serial_str("Details: ");
    let mut writer = SerialWriter;
    let _ = core::fmt::write(&mut writer, format_args!("{}", info));
    serial::write_serial_str("\n");

    loop {
        unsafe {
            core::arch::asm!("hlt");
        }
    }
}
