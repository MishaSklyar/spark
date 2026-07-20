use crate::ext4::{get_fs, Ext4Inode};

pub static mut INPUT_BUFFER: [u8; 256] = [0; 256];
pub static mut INPUT_HEAD: usize = 0;
pub static mut INPUT_TAIL: usize = 0;

pub fn push_input_char(c: u8) {
    unsafe {
        let next = (INPUT_TAIL + 1) % 256;
        if next != INPUT_HEAD {
            INPUT_BUFFER[INPUT_TAIL] = c;
            INPUT_TAIL = next;
        }
    }
}

pub fn pop_input_char() -> Option<u8> {
    unsafe {
        if INPUT_HEAD == INPUT_TAIL {
            None
        } else {
            let c = INPUT_BUFFER[INPUT_HEAD];
            INPUT_HEAD = (INPUT_HEAD + 1) % 256;
            Some(c)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum FileType {
    Regular,
    Tty,
    Null,
    Zero,
    Directory,
    ProcMeminfo,
}

#[derive(Clone)]
pub struct File {
    pub inode_num: u32,
    pub cursor: usize,
    pub size: usize,
    pub file_type: FileType,
    // Backing bytes for synthetic files (currently just /proc/meminfo).
    // Empty/unused for every other FileType variant.
    pub virtual_content: alloc::vec::Vec<u8>,
}

impl File {
    pub fn open_regular(inode_num: u32, size: usize) -> Self {
        Self {
            inode_num,
            cursor: 0,
            size,
            file_type: FileType::Regular,
            virtual_content: alloc::vec::Vec::new(),
        }
    }

    pub fn open_tty() -> Self {
        Self {
            inode_num: 0,
            cursor: 0,
            size: 0,
            file_type: FileType::Tty,
            virtual_content: alloc::vec::Vec::new(),
        }
    }

    pub fn open_null() -> Self {
        Self {
            inode_num: 0,
            cursor: 0,
            size: 0,
            file_type: FileType::Null,
            virtual_content: alloc::vec::Vec::new(),
        }
    }

    pub fn open_zero() -> Self {
        Self {
            inode_num: 0,
            cursor: 0,
            size: 0,
            file_type: FileType::Zero,
            virtual_content: alloc::vec::Vec::new(),
        }
    }

    // /proc/meminfo, generated fresh from the live physical frame
    // allocator (src/memory.rs) each time it's opened - matches busybox
    // `free`'s expectations (it parses this file directly as a fallback
    // when sys_sysinfo isn't available, and always via this path on
    // musl/Alpine's free applet for the buff/cache line).
    pub fn open_proc_meminfo() -> Self {
        use core::fmt::Write;
        let total_kb = crate::memory::total_managed_bytes() / 1024;
        let free_kb = crate::memory::free_managed_bytes() / 1024;
        let mut content = alloc::string::String::new();
        let _ = write!(
            content,
            "MemTotal:       {} kB\nMemFree:        {} kB\nMemAvailable:   {} kB\nBuffers:               0 kB\nCached:                0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n",
            total_kb, free_kb, free_kb
        );
        let bytes = content.into_bytes();
        let size = bytes.len();
        Self {
            inode_num: 0,
            cursor: 0,
            size,
            file_type: FileType::ProcMeminfo,
            virtual_content: bytes,
        }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        match self.file_type {
            FileType::Regular => {
                if self.cursor >= self.size {
                    return 0;
                }
                let to_read = core::cmp::min(buf.len(), self.size - self.cursor);
                let fs = get_fs();
                let inode = fs.read_inode(self.inode_num);
                let file_data = fs.read_file(&inode);
                
                buf[0..to_read].copy_from_slice(&file_data[self.cursor..(self.cursor + to_read)]);
                self.cursor += to_read;
                to_read
            }
            FileType::Tty => {
                if buf.is_empty() {
                    return 0;
                }

                // IDT gates are Interrupt Gates, so the CPU auto-clears IF on
                // entry to this syscall (int 0x80) and it's never restored
                // until the final iretq. Without re-enabling interrupts here,
                // this busy-wait loop deadlocks: PIC IRQ1 (keyboard) can
                // never be serviced while we're stuck waiting for it. Safe to
                // "sti" and leave it set - iretq restores the correct RFLAGS
                // (captured at interrupt entry) regardless of live EFLAGS.
                unsafe {
                    core::arch::asm!("sti");
                }

                loop {
                    // Check if we have a character in our keyboard input buffer
                    if let Some(c) = pop_input_char() {
                        buf[0] = c;
                        return 1;
                    }
                    
                    // Check if we have a character ready on the COM1 serial port
                    if unsafe { (crate::serial::inb(0x3FD) & 1) != 0 } {
                        let byte = unsafe { crate::serial::inb(0x3F8) };
                        buf[0] = byte;
                        return 1;
                    }
                    
                    // Pause/yield processor to avoid CPU burn
                    unsafe {
                        core::arch::asm!("pause");
                    }
                }
            }
            FileType::Null => {
                0
            }
            FileType::Zero => {
                for byte in buf.iter_mut() {
                    *byte = 0;
                }
                buf.len()
            }
            FileType::ProcMeminfo => {
                if self.cursor >= self.virtual_content.len() {
                    return 0;
                }
                let to_read = core::cmp::min(buf.len(), self.virtual_content.len() - self.cursor);
                buf[0..to_read].copy_from_slice(&self.virtual_content[self.cursor..self.cursor + to_read]);
                self.cursor += to_read;
                to_read
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, buf: &[u8]) -> usize {
        match self.file_type {
            FileType::Regular => {
                // Rootfs is read-only.
                // Returning success without writing, or returning error.
                // In our monolithic kernel, we can pretend the write succeeded,
                // which prevents tools from crashing!
                self.cursor += buf.len();
                buf.len()
            }
            FileType::Tty => {
                // Stdout / stderr write.
                // Output to serial port!
                for &byte in buf {
                    crate::serial::write_serial_byte(byte);
                }
                // Answer ANSI cursor-position-report queries (ESC [ 6 n).
                // Line editors (e.g. busybox ash) send this and block on a
                // read() waiting for a real terminal's "\x1b[row;colR"
                // response. We don't emulate a full VT100, so without this
                // the shell hangs forever before it ever processes
                // keyboard input. Fake a plausible response immediately.
                if buf.windows(4).any(|w| w == b"\x1b[6n") {
                    for &b in b"\x1b[1;1R" {
                        push_input_char(b);
                    }
                }
                buf.len()
            }
            FileType::Null => {
                buf.len()
            }
            FileType::Zero => {
                buf.len()
            }
            _ => 0,
        }
    }
}

// Global VFS open function
pub fn vfs_open(path: &str) -> Option<File> {
    if path == "/dev/console" || path == "/dev/tty" {
        return Some(File::open_tty());
    }
    if path == "/dev/null" {
        return Some(File::open_null());
    }
    if path == "/dev/zero" {
        return Some(File::open_zero());
    }
    if path == "/proc/meminfo" {
        return Some(File::open_proc_meminfo());
    }

    let fs = get_fs();
    if let Some(inode_num) = fs.lookup(path) {
        let inode = fs.read_inode(inode_num);
        let size = ((inode.i_size_high as u64) << 32 | inode.i_size_lo as u64) as usize;
        let is_dir = (inode.i_mode & 0xF000) == 0x4000;
        let file_type = if is_dir { FileType::Directory } else { FileType::Regular };

        Some(File {
            inode_num,
            cursor: 0,
            size,
            file_type,
            virtual_content: alloc::vec::Vec::new(),
        })
    } else {
        None
    }
}
