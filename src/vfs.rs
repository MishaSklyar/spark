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
    ProcNetDev,
    SocketTcp(smoltcp::iface::SocketHandle),
    SocketUdp(smoltcp::iface::SocketHandle),
    SocketIcmp(smoltcp::iface::SocketHandle),
    Urandom,
    Kmsg,
}

// xorshift64* PRNG, reseeded from the PIT tick count (src/idt.rs
// TIMER_TICKS) each time /dev/urandom is opened. Not cryptographically
// secure - just needs to look non-repeating to userspace (musl's
// getrandom()/arc4random callers, coreutils, etc), which this satisfies.
static mut URANDOM_STATE: u64 = 0;

fn urandom_next() -> u8 {
    unsafe {
        if URANDOM_STATE == 0 {
            URANDOM_STATE = crate::idt::TIMER_TICKS.wrapping_mul(2685821657736338717).wrapping_add(1);
        }
        URANDOM_STATE ^= URANDOM_STATE << 13;
        URANDOM_STATE ^= URANDOM_STATE >> 7;
        URANDOM_STATE ^= URANDOM_STATE << 17;
        (URANDOM_STATE.wrapping_mul(2685821657736338717) >> 56) as u8
    }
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

    pub fn open_urandom() -> Self {
        Self {
            inode_num: 0,
            cursor: 0,
            size: 0,
            file_type: FileType::Urandom,
            virtual_content: alloc::vec::Vec::new(),
        }
    }

    // /dev/kmsg: kernel log ring. No in-kernel log buffer exists yet, so
    // reads act like /dev/null (EOF) - only the write-sink side (userspace
    // writing log lines out) is implemented here.
    pub fn open_kmsg() -> Self {
        Self {
            inode_num: 0,
            cursor: 0,
            size: 0,
            file_type: FileType::Kmsg,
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

    pub fn open_proc_net_dev() -> Self {
        use core::fmt::Write;
        let mut content = alloc::string::String::new();
        let _ = write!(
            content,
            "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n  eth0:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0\n"
        );
        let bytes = content.into_bytes();
        let size = bytes.len();
        Self {
            inode_num: 0,
            cursor: 0,
            size,
            file_type: FileType::ProcNetDev,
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

                // If the userspace ext2 translator (src/fs_ipc.rs,
                // userspace/ext2_translator.c) is up, route through it -
                // same read logic, but going through the translator keeps
                // this path exercised/consistent with the write path
                // below rather than silently diverging. Falls back to the
                // original in-kernel read-only path (src/ext4.rs) if the
                // translator hasn't been spawned (or failed to mount).
                if crate::fs_ipc::translator_registered() {
                    let mut done = 0usize;
                    while done < to_read {
                        let chunk = core::cmp::min(to_read - done, crate::fs_ipc::REP_SIZE - 24);
                        let rep = crate::fs_ipc::call(
                            crate::fs_ipc::FS_OP_READ,
                            self.inode_num,
                            (self.cursor + done) as u64,
                            chunk as u32,
                            &[],
                        );
                        if rep.status != 0 || rep.len == 0 {
                            break;
                        }
                        let n = core::cmp::min(rep.len as usize, chunk);
                        buf[done..done + n].copy_from_slice(&rep.data[..n]);
                        done += n;
                        if n < chunk {
                            break; // short read (EOF/hole boundary)
                        }
                    }
                    self.cursor += done;
                    return done;
                }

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
            FileType::ProcNetDev => {
                if self.cursor >= self.virtual_content.len() {
                    return 0;
                }
                let to_read = core::cmp::min(buf.len(), self.virtual_content.len() - self.cursor);
                buf[0..to_read].copy_from_slice(&self.virtual_content[self.cursor..self.cursor + to_read]);
                self.cursor += to_read;
                to_read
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
            FileType::Urandom => {
                for byte in buf.iter_mut() {
                    *byte = urandom_next();
                }
                buf.len()
            }
            FileType::Kmsg => 0,
            FileType::SocketTcp(handle) => {
                // read(2) on a connected TCP socket: block (tick-driven,
                // same pattern as sys_nanosleep_real/sys_connect) until data
                // arrives, the peer closes, or a bounded timeout elapses.
                // Without this, musl's fread()/read() loop that wget uses
                // to pull the HTTP response silently sees 0 bytes forever.
                let start = unsafe { crate::idt::TIMER_TICKS };
                let timeout_ticks: u64 = 500; // 5s at 100Hz
                loop {
                    crate::net::poll();
                    let res = crate::net::with_tcp_socket(handle, |sock| {
                        if sock.can_recv() {
                            sock.recv_slice(buf).ok()
                        } else if !sock.may_recv() {
                            Some(0) // peer closed - EOF
                        } else {
                            None
                        }
                    });
                    match res {
                        Some(Some(n)) => return n,
                        _ => {}
                    }
                    let elapsed = unsafe { crate::idt::TIMER_TICKS }.wrapping_sub(start);
                    if elapsed > timeout_ticks {
                        return 0;
                    }
                    unsafe { core::arch::asm!("sti; hlt; cli"); }
                }
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, buf: &[u8]) -> usize {
        match self.file_type {
            FileType::SocketTcp(handle) => {
                // write(2) on a connected TCP socket: block until smoltcp's
                // send buffer has room, push the bytes, then poll once more
                // so the segment actually gets queued for TX instead of
                // sitting until the next scheduler-driven net::poll().
                let start = unsafe { crate::idt::TIMER_TICKS };
                let timeout_ticks: u64 = 500; // 5s at 100Hz
                loop {
                    crate::net::poll();
                    let res = crate::net::with_tcp_socket(handle, |sock| {
                        if sock.can_send() {
                            sock.send_slice(buf).ok()
                        } else {
                            None
                        }
                    });
                    if let Some(Some(n)) = res {
                        crate::net::poll();
                        return n;
                    }
                    let elapsed = unsafe { crate::idt::TIMER_TICKS }.wrapping_sub(start);
                    if elapsed > timeout_ticks {
                        return 0;
                    }
                    unsafe { core::arch::asm!("sti; hlt; cli"); }
                }
            }
            FileType::Regular => {
                // If the translator is up, do a real write (in-place only
                // for now - see ext2_translator.c's ext2_write TODO for
                // the file-growth/allocation gap). Otherwise fall back to
                // the old "pretend it succeeded" stub so tools that write
                // without checking (and everything did, before the
                // translator existed) don't crash.
                if crate::fs_ipc::translator_registered() {
                    let mut done = 0usize;
                    while done < buf.len() {
                        let chunk = core::cmp::min(buf.len() - done, crate::fs_ipc::REQ_SIZE - 20);
                        let rep = crate::fs_ipc::call(
                            crate::fs_ipc::FS_OP_WRITE,
                            self.inode_num,
                            (self.cursor + done) as u64,
                            chunk as u32,
                            &buf[done..done + chunk],
                        );
                        if rep.status != 0 || rep.len == 0 {
                            break;
                        }
                        let n = rep.len as usize;
                        done += n;
                        if n < chunk {
                            break; // couldn't write the whole chunk (e.g. hole - no alloc yet)
                        }
                    }
                    self.cursor += done;
                    if done == 0 && !buf.is_empty() {
                        // No in-place space left (past EOF / no block
                        // allocated there yet - see ext2_write's TODO,
                        // allocation isn't implemented). A write() that
                        // makes truly zero progress on a nonzero request
                        // isn't a real success case any real filesystem
                        // returns - callers (musl/busybox included) don't
                        // expect "wrote 0 bytes, no error" and just retry
                        // forever. Return a real -ENOSPC so callers stop.
                        return (-28i64) as usize; // -ENOSPC
                    }
                    return done;
                }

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
            FileType::Urandom => {
                buf.len()
            }
            FileType::Kmsg => {
                // Log line write - route to serial so it's at least
                // visible during boot/debugging (matches real /dev/kmsg's
                // "printk buffer" role loosely, without a real ring).
                for &byte in buf {
                    crate::serial::write_serial_byte(byte);
                }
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
    if path == "/dev/urandom" || path == "/dev/random" {
        return Some(File::open_urandom());
    }
    if path == "/dev/kmsg" {
        return Some(File::open_kmsg());
    }
    if path == "/proc/meminfo" {
        return Some(File::open_proc_meminfo());
    }
    if path == "/proc/net/dev" {
        return Some(File::open_proc_net_dev());
    }

    // Translator up: LOOKUP through it (also exercises the same path the
    // read/write hooks above depend on, instead of only using the
    // in-kernel read-only ext4.rs lookup and then routing reads/writes
    // elsewhere - keeps inode numbers consistent end to end).
    if crate::fs_ipc::translator_registered() {
        let rep = crate::fs_ipc::call(crate::fs_ipc::FS_OP_LOOKUP, 0, 0, path.len() as u32, path.as_bytes());
        if rep.status == 0 {
            let is_dir = (rep.mode & 0xF000) == 0x4000;
            let file_type = if is_dir { FileType::Directory } else { FileType::Regular };
            return Some(File {
                inode_num: rep.inode,
                cursor: 0,
                size: rep.size as usize,
                file_type,
                virtual_content: alloc::vec::Vec::new(),
            });
        }
        return None;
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
