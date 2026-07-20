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

    // Initialize Ext4 filesystem
    serial::write_serial_str("Initializing Ext4 Filesystem...\n");
    ext4::Ext4::init();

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
            
            // Initialize Scheduler
            serial::write_serial_str("Initializing Scheduler & Multitasking...\n");
            process::init_scheduler();
            
            // Spawn the loaded user init process (PID 1)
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
