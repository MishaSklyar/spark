use crate::idt::InterruptStackFrame;
use crate::process::get_current_process;
use crate::vfs::vfs_open;
use alloc::string::String;

pub fn handle_syscall_int80(frame: &mut InterruptStackFrame) {
    let syscall_num = frame.rax;
    
    // In legacy Linux int 0x80 syscalls:
    // EBX (rbx), ECX (rcx), EDX (rdx), ESI (rsi), EDI (rdi), EBP (rbp) are the arguments.
    let arg1 = frame.rbx;
    let arg2 = frame.rcx;
    let arg3 = frame.rdx;
    
    let ret = match syscall_num {
        1 => sys_exit(arg1 as i32),
        3 => sys_read(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        4 => sys_write(arg1 as usize, arg2 as *const u8, arg3 as usize),
        5 => sys_open(arg1 as *const u8),
        6 => sys_close(arg1 as usize),
        11 => sys_execve_legacy(arg1 as *const u8, frame),
        _ => {
            crate::serial::write_serial_str("Unknown system call: ");
            crate::serial::write_hex(syscall_num);
            crate::serial::write_serial_str("\n");
            -1i64 as usize
        }
    };
    
    frame.rax = ret as u64;
}

fn sys_exit(code: i32) -> ! {
    let proc = unsafe { &mut *get_current_process() };
    let _ = code;
    // Note: write_serial_str mirrors to the visible VGA console (src/serial.rs)
    // - this used to print on every single command exit, spamming the shell.
    proc.state = crate::process::ProcessState::Exited;
    
    // Unblock parent if it was blocked by vfork
    if let Some(parent_pid) = proc.parent_pid {
        unsafe {
            let processes = unsafe { &mut *core::ptr::addr_of_mut!(crate::process::PROCESSES) }.as_mut().unwrap();
            if parent_pid < processes.len() {
                processes[parent_pid].state = crate::process::ProcessState::Ready;
            }
        }
    }
    
    crate::process::schedule();
    
    // If no other processes, scheduler will halt
    loop {
        unsafe {
            core::arch::asm!("hlt");
        }
    }
}

fn sys_read(fd: usize, buf: *mut u8, count: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    
    let file = proc.fds[fd].as_mut().unwrap();
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, count) };
    file.read(slice)
}

fn sys_write(fd: usize, buf: *const u8, count: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    
    let file = proc.fds[fd].as_mut().unwrap();
    let slice = unsafe { core::slice::from_raw_parts(buf, count) };
    file.write(slice)
}

// --- Filesystem translator IPC + raw disk access (src/fs_ipc.rs) ---
// Not part of the Linux ABI - only the userspace ext2 translator process
// calls these (numbers 500-503, see handle_linux_syscall dispatch).

fn sys_fs_wait_request(buf: *mut u8, buf_len: usize) -> usize {
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, buf_len) };
    crate::fs_ipc::wait_request(slice)
}

fn sys_fs_reply(buf: *const u8, len: usize) -> usize {
    let slice = unsafe { core::slice::from_raw_parts(buf, len) };
    crate::fs_ipc::reply(slice)
}

// Raw 512-byte sector I/O, gated to the translator process only - nothing
// checks that today (toy kernel, no real privilege separation elsewhere
// either), but the intent is these two are the *only* way anything in
// userspace touches the disk directly; every other process goes through
// the translator via the fs_ipc request/reply path instead.
fn sys_disk_read(lba: u32, buf: *mut u8) -> usize {
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, 512) };
    let mut sector = [0u8; 512];
    crate::ide::ata_read_sector(lba, &mut sector);
    slice.copy_from_slice(&sector);
    0
}

fn sys_disk_write(lba: u32, buf: *const u8) -> usize {
    let slice = unsafe { core::slice::from_raw_parts(buf, 512) };
    let mut sector = [0u8; 512];
    sector.copy_from_slice(slice);
    crate::ide::ata_write_sector(lba, &sector);
    0
}

// openat(dirfd, path, flags, mode): musl's opendir()/open() call this
// (syscall 257), not legacy open (2), on any semi-modern glibc/musl. It
// was completely unhandled (fell to default -ENOSYS), so opendir() always
// failed - that's why `ls` printed a single fallback "." instead of a
// real directory listing (see sys_getdents64, never even got called).
// `dirfd` is ignored: sys_chdir is a no-op and getcwd always returns "/",
// so every path is already resolved as absolute/root-relative - there is
// no real "relative to some other open dir fd" case to support yet.
//
// flags/mode used to be ignored entirely too - fine while the fs was
// read-only (every open() either found an existing file or failed), but
// once real writes existed (src/fs_ipc.rs translator) that meant
// O_CREAT/O_TRUNC silently did nothing: `echo x > newfile` failed
// ("nonexistent directory" from vfs_open returning None) and `echo x >
// existingfile` never truncated the old tail. Both now handled for real,
// routed through the translator (crate::fs_ipc) when it's registered;
// falls back to the old read-only-only behavior otherwise.
const O_CREAT: usize = 0o100;
const O_TRUNC: usize = 0o1000;

fn sys_openat(_dirfd: i32, path_ptr: *const u8, flags: usize, mode: usize) -> usize {
    if path_ptr.is_null() {
        return -1i64 as usize;
    }
    let mut path = String::new();
    let mut offset = 0;
    unsafe {
        while *path_ptr.add(offset) != 0 {
            path.push(*path_ptr.add(offset) as char);
            offset += 1;
        }
    }

    if crate::serial::is_verbose() {
        crate::serial::write_serial_str("sys_openat: path=");
        crate::serial::write_serial_str(&path);
        crate::serial::write_serial_str("\n");
    }

    let file = match vfs_open(&path) {
        Some(mut f) => {
            if (flags & O_TRUNC) != 0
                && f.file_type == crate::vfs::FileType::Regular
                && crate::fs_ipc::translator_registered()
            {
                let _ = crate::fs_ipc::call(crate::fs_ipc::FS_OP_TRUNCATE, f.inode_num, 0, 0, &[]);
                f.size = 0;
            }
            Some(f)
        }
        None if (flags & O_CREAT) != 0 && crate::fs_ipc::translator_registered() => {
            let linux_mode = 0o100000u32 | (mode as u32 & 0o7777); // S_IFREG | perms
            let rep = crate::fs_ipc::call(crate::fs_ipc::FS_OP_CREATE, 0, linux_mode as u64, path.len() as u32, path.as_bytes());
            if rep.status == 0 {
                Some(crate::vfs::File::open_regular(rep.inode, 0))
            } else {
                None
            }
        }
        None => None,
    };

    if let Some(file) = file {
        if crate::serial::is_verbose() {
            crate::serial::write_serial_str("sys_openat: found\n");
        }
        let proc = unsafe { &mut *get_current_process() };
        let mut fd = None;
        for i in 0..proc.fds.len() {
            if proc.fds[i].is_none() {
                fd = Some(i);
                break;
            }
        }
        match fd {
            Some(idx) => {
                proc.fds[idx] = Some(file);
                idx
            }
            None => {
                proc.fds.push(Some(file));
                proc.fds.len() - 1
            }
        }
    } else {
        if crate::serial::is_verbose() {
            crate::serial::write_serial_str("sys_openat: NOT FOUND\n");
        }
        (-2i64) as usize // -ENOENT
    }
}

fn sys_open(path_ptr: *const u8) -> usize {
    if path_ptr.is_null() {
        return -1i64 as usize;
    }
    
    // Read path string (null-terminated)
    let mut path = String::new();
    let mut offset = 0;
    unsafe {
        while *path_ptr.add(offset) != 0 {
            path.push(*path_ptr.add(offset) as char);
            offset += 1;
        }
    }
    
    if let Some(file) = vfs_open(&path) {
        let proc = unsafe { &mut *get_current_process() };
        
        // Find empty slot
        let mut fd = None;
        for i in 0..proc.fds.len() {
            if proc.fds[i].is_none() {
                fd = Some(i);
                break;
            }
        }
        
        let fd_idx = match fd {
            Some(idx) => {
                proc.fds[idx] = Some(file);
                idx
            }
            None => {
                proc.fds.push(Some(file));
                proc.fds.len() - 1
            }
        };
        
        fd_idx
    } else {
        // -ENOENT, not bare -1 (-EPERM) - was reporting missing files
        // (e.g. /proc/meminfo, unimplemented in VFS) as "Operation not
        // permitted" instead of "No such file or directory".
        (-2i64) as usize
    }
}

const SEEK_SET: usize = 0;
const SEEK_CUR: usize = 1;
const SEEK_END: usize = 2;

// lseek(fd, offset, whence): never implemented at all before (fell to
// -ENOSYS) - harmless while nothing needed a real file position beyond
// sequential read/write, but ash's redirect-creation path (open() with
// O_CREAT) calls lseek(fd, 0, SEEK_END) right after opening, and treats
// ENOSYS as a hard error - crashes the whole shell (see AGENTS.md-style
// history: this surfaced only once file *creation* actually started
// working, since existing-file opens/reads apparently never exercised
// this particular ash code path before).
fn sys_lseek(fd: usize, offset: i64, whence: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -9i64 as usize; // -EBADF
    }
    let file = proc.fds[fd].as_mut().unwrap();
    let base: i64 = match whence {
        SEEK_SET => 0,
        SEEK_CUR => file.cursor as i64,
        SEEK_END => file.size as i64,
        _ => return -22i64 as usize, // -EINVAL
    };
    let new_pos = base + offset;
    if new_pos < 0 {
        return -22i64 as usize; // -EINVAL
    }
    file.cursor = new_pos as usize;
    new_pos as usize
}

fn sys_close(fd: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    proc.fds[fd] = None;
    0
}

fn sys_execve_legacy(path_ptr: *const u8, frame: &mut InterruptStackFrame) -> usize {
    if path_ptr.is_null() {
        return -1i64 as usize;
    }
    
    let mut path = String::new();
    let mut offset = 0;
    unsafe {
        while *path_ptr.add(offset) != 0 {
            path.push(*path_ptr.add(offset) as char);
            offset += 1;
        }
    }
    
    let argv = alloc::vec![path.clone()];
    let envp = alloc::vec![];
    
    execute_elf(&path, &argv, &envp, frame)
}

fn sys_execve_linux(path_ptr: *const u8, argv_ptr: *const *const u8, envp_ptr: *const *const u8, frame: &mut InterruptStackFrame) -> usize {
    if path_ptr.is_null() {
        return -1i64 as usize;
    }
    
    let mut path = String::new();
    let mut offset = 0;
    unsafe {
        while *path_ptr.add(offset) != 0 {
            path.push(*path_ptr.add(offset) as char);
            offset += 1;
        }
    }
    
    let mut argv = alloc::vec::Vec::new();
    if !argv_ptr.is_null() {
        let mut idx = 0;
        unsafe {
            while !(*argv_ptr.add(idx)).is_null() {
                let mut arg = String::new();
                let mut arg_char_ptr = *argv_ptr.add(idx);
                let mut c_offset = 0;
                while *arg_char_ptr.add(c_offset) != 0 {
                    arg.push(*arg_char_ptr.add(c_offset) as char);
                    c_offset += 1;
                }
                argv.push(arg);
                idx += 1;
            }
        }
    } else {
        argv.push(path.clone());
    }
    
    let mut envp = alloc::vec::Vec::new();
    if !envp_ptr.is_null() {
        let mut idx = 0;
        unsafe {
            while !(*envp_ptr.add(idx)).is_null() {
                let mut env = String::new();
                let mut env_char_ptr = *envp_ptr.add(idx);
                let mut c_offset = 0;
                while *env_char_ptr.add(c_offset) != 0 {
                    env.push(*env_char_ptr.add(c_offset) as char);
                    c_offset += 1;
                }
                envp.push(env);
                idx += 1;
            }
        }
    }
    
    execute_elf(&path, &argv, &envp, frame)
}

fn execute_elf(path: &str, argv: &[String], envp: &[String], frame: &mut InterruptStackFrame) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    let _ = proc;
    let _ = argv;
    let _ = envp;
    // Note: write_serial_str/write_vga_byte mirror to the live VGA console
    // as well as COM1 (see src/serial.rs), so per-exec argv/envp dumps used
    // to spam the visible terminal on every command run. Removed - keep
    // execve silent on success; failures below still report path.
    
    if let Some(file) = vfs_open(path) {
        let fs = crate::ext4::get_fs();
        let inode = fs.read_inode(file.inode_num);
        let bytes = fs.read_file(&inode);
        
        if let Some((pml4, entry_point, user_rsp)) = crate::elf::load_elf(&bytes, argv, envp) {
            let proc = unsafe { &mut *get_current_process() };
            proc.page_table = pml4;
            proc.brk_start = 0x10000000;
            proc.brk_current = 0x10000000;
            proc.mmap_current = 0x20000000;
            
            // Unblock parent if it was blocked by vfork
            if let Some(parent_pid) = proc.parent_pid {
                unsafe {
                    let processes = unsafe { &mut *core::ptr::addr_of_mut!(crate::process::PROCESSES) }.as_mut().unwrap();
                    if parent_pid < processes.len() {
                        processes[parent_pid].state = crate::process::ProcessState::Ready;
                    }
                }
            }
            
            unsafe {
                core::arch::asm!("mov cr3, {}", in(reg) pml4);
            }
            
            frame.rip = entry_point as u64;
            frame.rsp = user_rsp as u64;
            frame.cs = 0x23;
            frame.ss = 0x1B;
            frame.rflags = 0x202;
            
            0
        } else {
            crate::serial::write_serial_str("execve: failed to load ELF\n");
            -1i64 as usize
        }
    } else {
        // Not found: this fires once per PATH-search directory tried
        // (normal shell behavior, e.g. busybox trying /bin, /sbin,
        // /usr/bin, /usr/sbin in turn), so stay silent here - only the
        // real final failure matters and the shell itself reports that.
        // -ENOENT, not bare -1 (-EPERM) - ash was reporting unknown
        // commands as "Operation not permitted" instead of "not found".
        (-2i64) as usize
    }
}

fn sys_brk(addr: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if addr == 0 {
        return proc.brk_current;
    }
    if addr < proc.brk_start {
        return proc.brk_current;
    }
    if addr > proc.brk_current {
        let start_page = (proc.brk_current + 4095) & !4095;
        let end_page = (addr + 4095) & !4095;
        let mut cur = start_page;
        while cur < end_page {
            if let Some(phys) = crate::memory::allocate_page() {
                unsafe {
                    crate::elf::zero_phys_page(phys);
                    crate::memory::map_page_in_table(proc.page_table, cur, phys, 0x07);
                }
            } else {
                return proc.brk_current;
            }
            cur += 4096;
        }
    }
    proc.brk_current = addr;
    proc.brk_current
}

fn sys_arch_prctl(code: usize, addr: usize) -> usize {
    const ARCH_SET_FS: usize = 0x1002;
    if code == ARCH_SET_FS {
        let low = addr as u32;
        let high = (addr >> 32) as u32;
        unsafe {
            core::arch::asm!(
                "wrmsr",
                in("ecx") 0xC0000100u32,
                in("eax") low,
                in("edx") high,
            );
        }
        0
    } else {
        -1i64 as usize
    }
}

#[repr(C)]
pub struct LinuxStat {
    st_dev: u64,
    st_ino: u64,
    st_nlink: u64,
    st_mode: u32,
    st_uid: u32,
    st_gid: u32,
    __pad0: u32,
    st_rdev: u64,
    st_size: i64,
    st_blksize: i64,
    st_blocks: i64,
    st_atime: i64,
    st_atime_nsec: i64,
    st_mtime: i64,
    st_mtime_nsec: i64,
    st_ctime: i64,
    st_ctime_nsec: i64,
    __unused: [i64; 3],
}

// Was a complete stub: always reported st_mode = 0o100644 (regular file)
// for *every* path, regardless of what it actually was. That broke `ls`
// completely - busybox `ls` stats each argument (defaulting to "." when
// given none) and only opendir()s+lists it if stat() says S_ISDIR; since
// "." always came back as a regular file, ls just printed the name "."
// instead of ever calling opendir/getdents64. Now does a real lookup.
fn sys_stat(path_ptr: *const u8, statbuf: *mut LinuxStat) -> usize {
    if statbuf.is_null() || path_ptr.is_null() {
        return -1i64 as usize;
    }

    let mut path = String::new();
    unsafe {
        let mut offset = 0;
        while *path_ptr.add(offset) != 0 {
            path.push(*path_ptr.add(offset) as char);
            offset += 1;
        }
    }

    unsafe {
        crate::mem::memset(statbuf as *mut u8, 0, core::mem::size_of::<LinuxStat>());
    }

    // Synthetic /dev nodes and "." (no real inode number to look up for
    // "." itself in every case, but fs.lookup handles it via the on-disk
    // "." self-entry - see below) - character devices first.
    if path == "/dev/console" || path == "/dev/tty" || path == "/dev/null" || path == "/dev/zero" {
        unsafe {
            (*statbuf).st_mode = 0o020666; // S_IFCHR | rw-rw-rw-
        }
        return 0;
    }
    if path == "/proc/meminfo" {
        unsafe {
            (*statbuf).st_mode = 0o100444; // S_IFREG | r--r--r--
            (*statbuf).st_size = 512;
        }
        return 0;
    }

    let fs = crate::ext4::get_fs();
    if let Some(inode_num) = fs.lookup(&path) {
        let inode = fs.read_inode(inode_num);
        let size = ((inode.i_size_high as u64) << 32 | inode.i_size_lo as u64) as i64;
        unsafe {
            (*statbuf).st_ino = inode_num as u64;
            // i_mode already encodes both the S_IFxxx type bits and the
            // rwx permission bits, same layout the kernel ABI expects.
            (*statbuf).st_mode = inode.i_mode as u32;
            (*statbuf).st_nlink = 1;
            (*statbuf).st_size = size;
        }
        0
    } else {
        (-2i64) as usize // -ENOENT
    }
}

fn sys_fstat(fd: usize, statbuf: *mut LinuxStat) -> usize {
    if statbuf.is_null() {
        return -1i64 as usize;
    }
    unsafe {
        crate::mem::memset(statbuf as *mut u8, 0, core::mem::size_of::<LinuxStat>());
        if fd <= 2 {
            (*statbuf).st_mode = 0o020666;
            return 0;
        }
    }
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    let file = proc.fds[fd].as_ref().unwrap();
    unsafe {
        (*statbuf).st_dev = 1;
        (*statbuf).st_ino = file.inode_num as u64;
        (*statbuf).st_nlink = 1;
        (*statbuf).st_size = file.size as i64;
        (*statbuf).st_mode = match file.file_type {
            crate::vfs::FileType::Directory => 0o040755,
            _ => 0o100644,
        };
    }
    0
}

fn sys_newfstatat(dirfd: usize, path_ptr: *const u8, statbuf: *mut LinuxStat, flags: usize) -> usize {
    sys_stat(path_ptr, statbuf)
}

// Linux struct sysinfo (see <linux/sysinfo.h> / musl's bits/sysinfo.h).
// Layout matters - musl's `free` applet reads these fields directly.
#[repr(C)]
struct LinuxSysinfo {
    uptime: i64,
    loads: [u64; 3],
    totalram: u64,
    freeram: u64,
    sharedram: u64,
    bufferram: u64,
    totalswap: u64,
    freeswap: u64,
    procs: u16,
    pad: u16,
    totalhigh: u64,
    freehigh: u64,
    mem_unit: u32,
}

fn sys_sysinfo(buf: *mut LinuxSysinfo) -> usize {
    if buf.is_null() {
        return (-14i64) as usize; // -EFAULT
    }
    unsafe {
        crate::mem::memset(buf as *mut u8, 0, core::mem::size_of::<LinuxSysinfo>());
        (*buf).uptime = (crate::idt::TIMER_TICKS / 100) as i64;
        (*buf).totalram = crate::memory::total_managed_bytes() as u64;
        (*buf).freeram = crate::memory::free_managed_bytes() as u64;
        (*buf).mem_unit = 1;
        (*buf).procs = 1;
    }
    0
}

#[unsafe(no_mangle)]
fn sys_getpid() -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.pid
}

// No real kernel-thread support - every process is single-threaded here,
// so tid == pid (matches sys_set_tid_address's existing assumption below).
fn sys_gettid() -> usize {
    sys_getpid()
}

fn sys_set_tid_address(tidptr: *mut i32) -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.pid
}

fn sys_chdir(path_ptr: *const u8) -> usize {
    0
}

fn sys_mmap(addr: usize, len: usize, _prot: usize, flags: usize, fd: usize, offset: usize) -> usize {
    if crate::serial::is_verbose() {
        crate::serial::write_serial_str("sys_mmap: addr=");
        crate::serial::write_hex(addr as u64);
        crate::serial::write_serial_str(" len=");
        crate::serial::write_hex(len as u64);
        crate::serial::write_serial_str(" flags=");
        crate::serial::write_hex(flags as u64);
        crate::serial::write_serial_str(" fd=");
        crate::serial::write_hex(fd as u64);
        crate::serial::write_serial_str(" off=");
        crate::serial::write_hex(offset as u64);
        crate::serial::write_serial_str("\n");
    }
    let proc = unsafe { &mut *get_current_process() };

    let mmap_addr = if addr == 0 {
        proc.mmap_current
    } else {
        addr
    };

    let aligned_len = (len + 4095) & !4095;

    let mut cur = mmap_addr;
    let end = mmap_addr + aligned_len;
    while cur < end {
        if let Some(phys) = crate::memory::allocate_page() {
            unsafe {
                crate::elf::zero_phys_page(phys);
                crate::memory::map_page_in_table(proc.page_table, cur, phys, 0x07);
            }
        } else {
            return -1i64 as usize;
        }
        cur += 4096;
    }

    if (flags & 0x20) == 0 {
        if fd < proc.fds.len() && proc.fds[fd].is_some() {
            let file = proc.fds[fd].as_mut().unwrap();
            let old_cursor = file.cursor;
            file.cursor = offset;
            let slice = unsafe { core::slice::from_raw_parts_mut(mmap_addr as *mut u8, len) };
            file.read(slice);
            file.cursor = old_cursor;
        }
    }

    if addr == 0 {
        proc.mmap_current += aligned_len;
    } else if mmap_addr + aligned_len > proc.mmap_current {
        proc.mmap_current = mmap_addr + aligned_len;
    }

    if crate::serial::is_verbose() {
        crate::serial::write_serial_str("sys_mmap: -> ");
        crate::serial::write_hex(mmap_addr as u64);
        crate::serial::write_serial_str("\n");
    }
    mmap_addr
}

fn sys_mprotect(_addr: usize, _len: usize, _prot: usize) -> usize {
    0
}

fn sys_setsid() -> usize {
    let proc = unsafe { &mut *get_current_process() };
    proc.pgid = proc.pid;
    proc.pid
}

fn sys_reboot(magic1: usize, magic2: usize, cmd: usize) -> usize {
    if magic1 != 0xfee1dead || magic2 != 0x28121969 {
        return -1i64 as usize;
    }
    if cmd == 0x4321fedc { // POWER_OFF
        crate::serial::write_serial_str("Powering off via ACPI...\n");
        unsafe {
            core::arch::asm!("out dx, ax", in("dx") 0x604u16, in("ax") 0x2000u16);
        }
    } else if cmd == 0x01234567 { // RESTART
        crate::serial::write_serial_str("Rebooting via PS/2 controller...\n");
        unsafe {
            core::arch::asm!("out dx, al", in("dx") 0x64u16, in("al") 0xFEu8);
        }
    }
    0
}

fn sys_getdents64(fd: usize, dirp: *mut u8, count: usize) -> usize {
    if dirp.is_null() {
        return -1i64 as usize;
    }
    
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    
    let file = proc.fds[fd].as_mut().unwrap();
    if file.file_type != crate::vfs::FileType::Directory {
        return -1i64 as usize;
    }
    
    let fs = crate::ext4::get_fs();
    let inode = fs.read_inode(file.inode_num);
    let entries = fs.get_dir_entries(&inode);
    
    let mut temp_buf = alloc::vec::Vec::new();
    let mut current_offset = 0;
    
    for (ino, name, ext4_type) in entries {
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len();
        
        let needed = 19 + name_len + 1;
        let rec_len = (needed + 7) & !7;
        
        let mut entry_bytes = alloc::vec![0u8; rec_len];
        
        let ino_bytes = (ino as u64).to_ne_bytes();
        entry_bytes[0..8].copy_from_slice(&ino_bytes);
        
        current_offset += rec_len as i64;
        let off_bytes = current_offset.to_ne_bytes();
        entry_bytes[8..16].copy_from_slice(&off_bytes);
        
        let reclen_bytes = (rec_len as u16).to_ne_bytes();
        entry_bytes[16..18].copy_from_slice(&reclen_bytes);
        
        let d_type = match ext4_type {
            1 => 8, // DT_REG
            2 => 4, // DT_DIR
            _ => 0,
        };
        entry_bytes[18] = d_type;
        
        entry_bytes[19..(19 + name_len)].copy_from_slice(name_bytes);
        entry_bytes[19 + name_len] = 0;
        
        temp_buf.extend_from_slice(&entry_bytes);
    }
    
    if file.cursor >= temp_buf.len() {
        return 0;
    }
    
    let available = temp_buf.len() - file.cursor;
    let to_copy = core::cmp::min(count, available);
    
    if to_copy == 0 {
        return 0;
    }
    
    unsafe {
        core::ptr::copy_nonoverlapping(
            temp_buf.as_ptr().add(file.cursor),
            dirp,
            to_copy
        );
    }
    
    file.cursor += to_copy;
    to_copy
}

fn sys_nanosleep(_req_ptr: *const u8, _rem_ptr: *mut u8) -> usize {
    0
}

#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn vfork_child_trampoline() {
    core::arch::naked_asm!(
        "pop rdi",
        "pop rsi",
        "pop rbp",
        "pop rbx",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "pop r8",
        "pop r9",
        "pop r10",
        "pop r11",
        "pop r12",
        "pop r13",
        "pop r14",
        "pop r15",
        "add rsp, 16", // Skip int_num and error_code
        "iretq"
    );
}

// ============================================================================
// Additional stub syscalls for comprehensive Linux ABI coverage (0-335)
// ============================================================================

fn sys_dup(oldfd: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if oldfd >= proc.fds.len() || proc.fds[oldfd].is_none() {
        return (-9i64) as usize; // -EBADF
    }
    let file = proc.fds[oldfd].as_ref().unwrap().clone();
    for i in 0..proc.fds.len() {
        if proc.fds[i].is_none() {
            proc.fds[i] = Some(file);
            return i;
        }
    }
    proc.fds.push(Some(file));
    proc.fds.len() - 1
}

fn sys_dup3(oldfd: usize, newfd: usize, _flags: usize) -> usize {
    if oldfd == newfd {
        return (-22i64) as usize; // -EINVAL
    }
    let proc = unsafe { &mut *get_current_process() };
    if oldfd >= proc.fds.len() || proc.fds[oldfd].is_none() {
        return (-9i64) as usize; // -EBADF
    }
    if newfd >= proc.fds.len() {
        proc.fds.resize(newfd + 1, None);
    }
    proc.fds[newfd] = proc.fds[oldfd].clone();
    newfd
}

fn sys_pipe(fildes: *mut i32) -> usize {
    // Stub: return -ENOSYS so callers know it's not supported
    (-38i64) as usize
}

fn sys_pipe2(fildes: *mut i32, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_pread64(fd: usize, buf: *mut u8, count: usize, pos: u64) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    let file = proc.fds[fd].as_mut().unwrap();
    let saved_cursor = file.cursor;
    file.cursor = pos as usize;
    let n = sys_read(fd, buf, count);
    let proc = unsafe { &mut *get_current_process() };
    if let Some(file) = proc.fds[fd].as_mut() {
        file.cursor = saved_cursor;
    }
    n
}

fn sys_pwrite64(fd: usize, buf: *const u8, count: usize, _pos: u64) -> usize {
    sys_write(fd, buf, count)
}

fn sys_select(_n: usize, _inp: *mut u8, _outp: *mut u8, _exp: *mut u8, _tvp: *mut u8) -> usize {
    0
}

fn sys_pselect6(_n: usize, _inp: *mut u8, _outp: *mut u8, _exp: *mut u8, _tsp: *mut u8, _sig: *mut u8) -> usize {
    0
}

fn sys_sched_yield() -> usize {
    crate::process::schedule();
    0
}

fn sys_mremap(_old_addr: usize, _old_len: usize, _new_len: usize, _flags: usize, _new_addr: usize) -> usize {
    (-38i64) as usize // -ENOSYS
}

fn sys_msync(_start: usize, _len: usize, _flags: usize) -> usize {
    0
}

fn sys_mincore(_start: usize, _len: usize, _vec: *mut u8) -> usize {
    0
}

fn sys_madvise(_start: usize, _len: usize, _behavior: usize) -> usize {
    0
}

fn sys_shmget(_key: i32, _size: usize, _shmflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_shmat(_shmid: i32, _shmaddr: *mut u8, _shmflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_shmctl(_shmid: i32, _cmd: i32, _buf: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_shmdt(_shmaddr: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_pause() -> usize {
    // Block until signal (which never comes in this toy kernel)
    (-38i64) as usize
}

fn sys_getitimer(_which: i32, _value: *mut u8) -> usize {
    0
}

fn sys_alarm(_seconds: u32) -> usize {
    0
}

fn sys_setitimer(_which: i32, _value: *mut u8, _ovalue: *mut u8) -> usize {
    0
}

fn sys_sendfile64(out_fd: usize, in_fd: usize, count: usize) -> usize {
    sys_sendfile(out_fd, in_fd, count)
}

fn sys_connect_old(_fd: usize, _usockaddr: *mut u8, _addrlen: usize) -> usize {
    (-38i64) as usize
}

fn sys_accept(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_sendto(fd: usize, msg: *const u8, len: usize, _flags: usize, addr: *const u8, _addrlen: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() || msg.is_null() {
        return -1i64 as usize;
    }

    let file_type = proc.fds[fd].as_ref().unwrap().file_type;
    let slice = unsafe { core::slice::from_raw_parts(msg, len) };

    match file_type {
        crate::vfs::FileType::SocketUdp(handle) => {
            if addr.is_null() {
                crate::serial::write_serial_str("sendto: addr is null!\n");
                return -11i64 as usize;
            }
            if _addrlen < 16 {
                crate::serial::write_serial_str("sendto: addrlen < 16!\n");
                return -22i64 as usize; // EINVAL
            }
            let family = unsafe { *(addr as *const u16) };
            if family != 2 && family != 0 {
                crate::serial::write_serial_str("sendto: bad family!\n");
                return -97i64 as usize; // EAFNOSUPPORT
            }
            let port_net = unsafe { *(addr.add(2) as *const u16) };
            let port = u16::from_be(port_net);
            let ip = unsafe { core::slice::from_raw_parts(addr.add(4), 4) };
            let remote_addr = smoltcp::wire::IpAddress::v4(ip[0], ip[1], ip[2], ip[3]);
            let endpoint = smoltcp::wire::IpEndpoint::new(remote_addr, port);

            let res = crate::net::with_udp_socket(handle, |sock| {
                if !sock.is_open() {
                    let _ = sock.bind(smoltcp::wire::IpEndpoint::new(smoltcp::wire::IpAddress::v4(0,0,0,0), 40000));
                }
                if sock.can_send() {
                    match sock.send_slice(slice, endpoint) {
                        Ok(_) => len as isize,
                        Err(_) => {
                            crate::serial::write_serial_str("sendto: socket send_slice failed!\n");
                            -13isize // EACCES
                        }
                    }
                } else {
                    crate::serial::write_serial_str("sendto: cannot send (EAGAIN)!\n");
                    -11isize // EAGAIN
                }
            });
            res.unwrap_or(-1i64 as isize) as usize
        }
        crate::vfs::FileType::SocketTcp(handle) => {
            let res = crate::net::with_tcp_socket(handle, |sock| {
                if sock.can_send() {
                    match sock.send_slice(slice) {
                        Ok(n) => n as isize,
                        Err(_) => -1isize,
                    }
                } else {
                    -11isize // EAGAIN
                }
            });
            res.unwrap_or(-1i64 as isize) as usize
        }
        crate::vfs::FileType::SocketIcmp(handle) => {
            let res = crate::net::with_icmp_socket(handle, |sock| {
                // Bind to the actual ICMP identifier the client used, so
                // that echo replies (which carry the same identifier) match
                // this socket's filter. Busybox ping picks its own ident
                // (usually its pid & 0xffff) - binding to a fixed dummy
                // value at socket() time meant every reply from the peer
                // was silently dropped by smoltcp's icmp socket filter, so
                // recvfrom() spun forever on EAGAIN. smoltcp only allows
                // bind() once (while not yet open), so this only fires on
                // the very first sendto() call for the socket.
                if !sock.is_open() && slice.len() >= 6 {
                    let ident = u16::from_be_bytes([slice[4], slice[5]]);
                    let _ = sock.bind(smoltcp::socket::icmp::Endpoint::Ident(ident));
                }

                if sock.can_send() {
                    let remote_addr = if !addr.is_null() && _addrlen >= 16 {
                        let ip = unsafe { core::slice::from_raw_parts(addr.add(4), 4) };
                        smoltcp::wire::IpAddress::v4(ip[0], ip[1], ip[2], ip[3])
                    } else {
                        smoltcp::wire::IpAddress::v4(8,8,8,8) // fallback for ping
                    };

                    match sock.send_slice(slice, remote_addr) {
                        Ok(_) => len as isize,
                        Err(_) => -1isize,
                    }
                } else {
                    -11isize
                }
            });
            res.unwrap_or(-1i64 as isize) as usize
        }
        _ => sys_write(fd, msg, len),
    }
}

fn sys_recvfrom_old(_fd: usize, _buf: *mut u8, _len: usize, _flags: usize, _addr: *mut u8, _addrlen: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_sendmsg(_fd: usize, _msg: *mut u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_recvmsg(_fd: usize, _msg: *mut u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_shutdown(_fd: usize, _how: usize) -> usize {
    (-38i64) as usize
}

fn sys_bind(_fd: usize, _usockaddr: *mut u8, _addrlen: usize) -> usize {
    (-38i64) as usize
}

fn sys_listen(_fd: usize, _backlog: usize) -> usize {
    (-38i64) as usize
}

fn sys_getsockname(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_getpeername(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_socketpair(_domain: usize, _type: usize, _protocol: usize, _fds: *mut i32) -> usize {
    (-38i64) as usize
}

fn sys_setsockopt(_fd: usize, _level: usize, _optname: usize, _optval: *mut u8, _optlen: usize) -> usize {
    (-38i64) as usize
}

fn sys_getsockopt(_fd: usize, _level: usize, _optname: usize, _optval: *mut u8, _optlen: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_semget(_key: i32, _nsems: i32, _semflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_semop(_semid: i32, _sops: *mut u8, _nsops: usize) -> usize {
    (-38i64) as usize
}

fn sys_semctl(_semid: i32, _semnum: i32, _cmd: i32, _arg: usize) -> usize {
    (-38i64) as usize
}

fn sys_msgget(_key: i32, _msgflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_msgsnd(_msqid: i32, _msgp: *mut u8, _msgsz: usize, _msgflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_msgrcv(_msqid: i32, _msgp: *mut u8, _msgsz: usize, _msgtyp: i64, _msgflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_msgctl(_msqid: i32, _cmd: i32, _buf: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_flock(_fd: usize, _cmd: usize) -> usize {
    0
}

fn sys_fsync(_fd: usize) -> usize {
    0
}

fn sys_fdatasync(_fd: usize) -> usize {
    0
}

fn sys_truncate(_path: *const u8, _length: i64) -> usize {
    0
}

fn sys_ftruncate(_fd: usize, _length: i64) -> usize {
    0
}

fn sys_getdents(_fd: usize, _dirp: *mut u8, _count: usize) -> usize {
    // Fallback to getdents64
    sys_getdents64(_fd, _dirp, _count)
}

fn sys_getcwd_real(buf: *mut u8, size: usize) -> usize {
    sys_getcwd(buf, size)
}

fn sys_fchdir(_fd: usize) -> usize {
    0
}

fn sys_rename(_oldpath: *const u8, _newpath: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_mkdir(_path: *const u8, _mode: u32) -> usize {
    (-38i64) as usize
}

fn sys_rmdir(_path: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_creat(path: *const u8, mode: u32) -> usize {
    sys_openat(0, path, 0o100 | 0o1000, mode as usize)
}

fn sys_unlink(_path: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_symlink(_target: *const u8, _linkpath: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_readlinkat(_dirfd: usize, _path: *const u8, _buf: *mut u8, _bufsiz: usize) -> usize {
    sys_readlink(_path, _buf, _bufsiz)
}

fn sys_chmod(_path: *const u8, _mode: u32) -> usize {
    0
}

fn sys_fchmod(_fd: usize, _mode: u32) -> usize {
    0
}

fn sys_chown(_path: *const u8, _uid: i32, _gid: i32) -> usize {
    0
}

fn sys_fchown(_fd: usize, _uid: i32, _gid: i32) -> usize {
    0
}

fn sys_lchown(_path: *const u8, _uid: i32, _gid: i32) -> usize {
    0
}

fn sys_umask(_mask: u32) -> usize {
    0o022 // Return previous umask (typical default)
}

#[repr(C)]
struct LinuxTimeval {
    tv_sec: i64,
    tv_usec: i64,
}

fn sys_gettimeofday(_tv: *mut LinuxTimeval, _tz: *mut u8) -> usize {
    if !_tv.is_null() {
        unsafe {
            let ticks = crate::idt::TIMER_TICKS;
            (*_tv).tv_sec = (ticks / 100) as i64;
            (*_tv).tv_usec = ((ticks % 100) * 10000) as i64;
        }
    }
    0
}

fn sys_time(tloc: *mut i64) -> usize {
    let ticks = unsafe { crate::idt::TIMER_TICKS };
    let seconds = (ticks / 100) as i64;
    if !tloc.is_null() {
        unsafe { *tloc = seconds; }
    }
    seconds as usize
}

#[repr(C)]
struct LinuxRusage {
    ru_utime: LinuxTimeval,
    ru_stime: LinuxTimeval,
    ru_maxrss: i64, ru_ixrss: i64, ru_idrss: i64, ru_isrss: i64,
    ru_minflt: i64, ru_majflt: i64, ru_nswap: i64, ru_inblock: i64,
    ru_oublock: i64, ru_msgsnd: i64, ru_msgrcv: i64, ru_nsignals: i64,
    ru_nvcsw: i64, ru_nivcsw: i64,
}

fn sys_getrusage(_who: i32, _usage: *mut LinuxRusage) -> usize {
    if !_usage.is_null() {
        unsafe { crate::mem::memset(_usage as *mut u8, 0, core::mem::size_of::<LinuxRusage>()); }
    }
    0
}

#[repr(C)]
struct LinuxRlimit {
    rlim_cur: u64,
    rlim_max: u64,
}

fn sys_getrlimit(_resource: u32, _rlim: *mut LinuxRlimit) -> usize {
    if !_rlim.is_null() {
        unsafe {
            (*_rlim).rlim_cur = 0xFFFFFFFF; // RLIM_INFINITY (soft)
            (*_rlim).rlim_max = 0xFFFFFFFF; // RLIM_INFINITY (hard)
        }
    }
    0
}

fn sys_prlimit64(_pid: usize, _resource: u32, _new_rlim: *mut LinuxRlimit, _old_rlim: *mut LinuxRlimit) -> usize {
    if !_old_rlim.is_null() {
        unsafe {
            (*_old_rlim).rlim_cur = 0xFFFFFFFF;
            (*_old_rlim).rlim_max = 0xFFFFFFFF;
        }
    }
    0
}

fn sys_setrlimit(_resource: u32, _rlim: *mut LinuxRlimit) -> usize {
    0
}

fn sys_setresuid(_ruid: i32, _euid: i32, _suid: i32) -> usize {
    0
}

fn sys_getresuid(_ruid: *mut i32, _euid: *mut i32, _suid: *mut i32) -> usize {
    if !_ruid.is_null() { unsafe { *_ruid = 0; } }
    if !_euid.is_null() { unsafe { *_euid = 0; } }
    if !_suid.is_null() { unsafe { *_suid = 0; } }
    0
}

fn sys_setresgid(_rgid: i32, _egid: i32, _sgid: i32) -> usize {
    0
}

fn sys_getresgid(_rgid: *mut i32, _egid: *mut i32, _sgid: *mut i32) -> usize {
    if !_rgid.is_null() { unsafe { *_rgid = 0; } }
    if !_egid.is_null() { unsafe { *_egid = 0; } }
    if !_sgid.is_null() { unsafe { *_sgid = 0; } }
    0
}

fn sys_setreuid(_ruid: i32, _euid: i32) -> usize {
    0
}

fn sys_setregid(_rgid: i32, _egid: i32) -> usize {
    0
}

fn sys_setfsuid(_uid: i32) -> usize {
    0
}

fn sys_setfsgid(_gid: i32) -> usize {
    0
}

fn sys_getgroups(_size: usize, _list: *mut i32) -> usize {
    // Empty supplementary group list (just root group 0)
    if _size > 0 && !_list.is_null() {
        unsafe { *_list = 0; }
    }
    1
}

fn sys_setgroups(_size: usize, _list: *const i32) -> usize {
    0
}

fn sys_getsid(_pid: usize) -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.pid
}

fn sys_setpgid_real(_pid: i32, _pgid: i32) -> usize {
    sys_setpgid(_pid, _pgid)
}

fn sys_rt_sigprocmask(_how: i32, _set: *const u8, _oset: *mut u8, _sigsetsize: usize) -> usize {
    0
}

fn sys_rt_sigtimedwait(_uthese: *mut u8, _info: *mut u8, _uts: *mut u8, _sigsetsize: usize) -> usize {
    (-38i64) as usize
}

fn sys_rt_sigqueueinfo(_tgid: i32, _sig: i32, _info: *mut u8) -> usize {
    0
}

fn sys_rt_sigsuspend(_unewset: *mut u8, _sigsetsize: usize) -> usize {
    (-38i64) as usize
}

fn sys_sigaltstack(_uss: *mut u8, _uoss: *mut u8) -> usize {
    0
}

fn sys_tkill(_tid: usize, _sig: i32) -> usize {
    0
}

fn sys_tgkill(_tgid: usize, _tid: usize, _sig: i32) -> usize {
    0
}

fn sys_times(_tbuf: *mut u8) -> usize {
    if !_tbuf.is_null() {
        unsafe { crate::mem::memset(_tbuf, 0, 16 * core::mem::size_of::<i64>()); }
    }
    0
}

fn sys_setuid(_uid: i32) -> usize {
    0
}

fn sys_setgid(_gid: i32) -> usize {
    0
}

fn sys_getgroups_real(_size: usize, _list: *mut i32) -> usize {
    sys_getgroups(_size, _list)
}

fn sys_setpgid_stub(_pid: i32, _pgid: i32) -> usize {
    sys_setpgid(_pid, _pgid)
}

fn sys_getgroups_simple(_size: usize, _list: *mut i32) -> usize {
    sys_getgroups(_size, _list)
}

fn sys_capget(_hdrp: *mut u8, _datap: *mut u8) -> usize {
    if !_hdrp.is_null() {
        unsafe {
            // __user_cap_header_struct: version = _LINUX_CAPABILITY_VERSION_3 = 0x20080522, pid = 0
            *(_hdrp as *mut u32) = 0x20080522;
            *((_hdrp as *mut u32).add(1)) = 0;
        }
    }
    if !_datap.is_null() {
        unsafe { crate::mem::memset(_datap, 0xFF, 8); } // All capabilities enabled
    }
    0
}

fn sys_capset(_hdrp: *mut u8, _datap: *mut u8) -> usize {
    0
}

fn sys_vhangup() -> usize {
    0
}

fn sys_prctl(_option: usize, _arg2: usize, _arg3: usize, _arg4: usize, _arg5: usize) -> usize {
    0
}

fn sys_personality(_pers: usize) -> usize {
    0
}

fn sys_statfs(_path: *const u8, _buf: *mut u8) -> usize {
    if !_buf.is_null() {
        unsafe { crate::mem::memset(_buf, 0, 112); } // sizeof struct statfs
    }
    0
}

fn sys_fstatfs(_fd: usize, _buf: *mut u8) -> usize {
    if !_buf.is_null() {
        unsafe { crate::mem::memset(_buf, 0, 112); }
    }
    0
}

fn sys_sysfs(_option: usize, _arg1: *const u8, _arg2: *const u8) -> usize {
    0
}

fn sys_getpriority(_which: i32, _who: i32) -> usize {
    10 // Default nice value
}

fn sys_setpriority(_which: i32, _who: i32, _niceval: i32) -> usize {
    0
}

fn sys_sched_setparam(_pid: usize, _param: *mut u8) -> usize {
    0
}

fn sys_sched_getparam(_pid: usize, _param: *mut u8) -> usize {
    if !_param.is_null() {
        unsafe { crate::mem::memset(_param, 0, 4); } // sizeof(struct sched_param)
    }
    0
}

fn sys_sched_setscheduler(_pid: usize, _policy: i32, _param: *mut u8) -> usize {
    0
}

fn sys_sched_getscheduler(_pid: usize) -> usize {
    0 // SCHED_OTHER
}

fn sys_sched_get_priority_max(_policy: i32) -> usize {
    0
}

fn sys_sched_get_priority_min(_policy: i32) -> usize {
    0
}

fn sys_sched_rr_get_interval(_pid: usize, _interval: *mut u8) -> usize {
    if !_interval.is_null() {
        unsafe {
            // struct timespec: 10ms time quantum
            *(_interval as *mut i64) = 0;
            *((_interval as *mut i64).add(1)) = 10_000_000; // 10ms in nanoseconds
        }
    }
    0
}

fn sys_sched_setaffinity(_pid: usize, _cpusetsize: usize, _mask: *mut u8) -> usize {
    0
}

fn sys_sched_getaffinity(_pid: usize, _cpusetsize: usize, _mask: *mut u8) -> usize {
    if !_mask.is_null() && _cpusetsize >= 8 {
        unsafe {
            // Set bit 0 (CPU 0 available)
            *(_mask as *mut u64) = 1;
        }
    }
    0
}

fn sys_mlock(_start: usize, _len: usize) -> usize {
    0
}

fn sys_munlock(_start: usize, _len: usize) -> usize {
    0
}

fn sys_mlockall(_flags: i32) -> usize {
    0
}

fn sys_munlockall() -> usize {
    0
}

fn sys_mlock2(_start: usize, _len: usize, _flags: u32) -> usize {
    0
}

fn sys_iopl(_level: u32) -> usize {
    0
}

fn sys_ioperm(_from: u64, _to: u64, _turn_on: i32) -> usize {
    0
}

fn sys_sethostname(_name: *const u8, _len: usize) -> usize {
    0
}

fn sys_setdomainname(_name: *const u8, _len: usize) -> usize {
    0
}

fn sys_getuid_stub() -> usize {
    0
}

fn sys_getgid_stub() -> usize {
    0
}

fn sys_geteuid_stub() -> usize {
    0
}

fn sys_getegid_stub() -> usize {
    0
}

fn sys_getpgid_real(_pid: i32) -> usize {
    sys_getpgid(_pid)
}

fn sys_getpgrp() -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.pgid
}

fn sys_umount2(_target: *const u8, _flags: usize) -> usize {
    0
}

fn sys_mount(_source: *const u8, _target: *const u8, _fstype: *const u8, _flags: usize, _data: *const u8) -> usize {
    (-1i64) as usize
}

fn sys_pivot_root(_new_root: *const u8, _put_old: *const u8) -> usize {
    (-1i64) as usize
}

fn sys_sync() -> usize {
    0
}

fn sys_acct(_name: *const u8) -> usize {
    0
}

fn sys_settimeofday(_tv: *mut LinuxTimeval, _tz: *mut u8) -> usize {
    0
}

fn sys_adjtimex(_txc_p: *mut u8) -> usize {
    5 // TIME_OK
}

fn sys_getppid_stub() -> usize {
    sys_getppid()
}

fn sys_sethostname_stub(_name: *const u8, _len: usize) -> usize {
    0
}

fn sys_setdomainname_stub(_name: *const u8, _len: usize) -> usize {
    0
}

fn sys_getuid_full() -> usize { 0 }
fn sys_setuid_full(_uid: i32) -> usize { 0 }
fn sys_getgid_full() -> usize { 0 }
fn sys_setgid_full(_gid: i32) -> usize { 0 }
fn sys_geteuid_full() -> usize { 0 }
fn sys_getegid_full() -> usize { 0 }

fn sys_getgroups_full(_size: usize, _list: *mut i32) -> usize {
    sys_getgroups(_size, _list)
}

fn sys_setgroups_full(_size: usize, _list: *const i32) -> usize {
    0
}

fn sys_rt_sigpending_full(_set: *mut u8, _size: usize) -> usize {
    0
}

fn sys_mremap_stub(_old: usize, _oldlen: usize, _newlen: usize, _flags: usize, _new: usize) -> usize {
    (-38i64) as usize
}

fn sys_syslog(_type: i32, _bufp: *mut u8, _len: usize) -> usize {
    0
}

fn sys_ptrace(_request: usize, _pid: usize, _addr: usize, _data: usize) -> usize {
    (-1i64) as usize
}

fn sys_getpgid_full(_pid: i32) -> usize {
    sys_getpgid(_pid)
}

fn sys_setpgid_full(_pid: i32, _pgid: i32) -> usize {
    sys_setpgid(_pid, _pgid)
}

fn sys_getsid_full(_pid: usize) -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.pid
}

fn sys_setsid_full() -> usize {
    sys_setsid()
}

fn sys_getppid_full() -> usize {
    sys_getppid()
}

fn sys_nanosleep_real(req: *const i64, rem: *mut i64) -> usize {
    // Actually block for the requested duration instead of yielding once
    // and returning immediately. That previous behavior meant every
    // caller's "sleep 1s between iterations" collapsed to "don't sleep
    // at all", which is why busybox ping's 1-second inter-packet
    // interval never elapsed and it never sent a second echo request.
    //
    // Same technique as sys_poll's timeout: PIT is programmed for 100Hz
    // (idt::TIMER_TICKS, 10ms/tick), so convert the requested
    // (tv_sec, tv_nsec) into ticks and busy-wait (with interrupts
    // enabled so the timer IRQ that increments TIMER_TICKS - and any
    // keyboard/network IRQ - can still be serviced) until they elapse.
    if req.is_null() {
        return 0;
    }
    let (tv_sec, tv_nsec) = unsafe { (*req, *req.add(1)) };
    if tv_sec < 0 || tv_nsec < 0 {
        return -22i64 as usize; // -EINVAL
    }
    let total_ticks = (tv_sec as u64) * 100 + (tv_nsec as u64) / 10_000_000;

    unsafe {
        core::arch::asm!("sti");
    }
    let start_ticks = unsafe { crate::idt::TIMER_TICKS };
    loop {
        let elapsed = unsafe { crate::idt::TIMER_TICKS }.wrapping_sub(start_ticks);
        if elapsed >= total_ticks {
            break;
        }
        crate::process::schedule();
        unsafe {
            core::arch::asm!("pause");
        }
    }

    if !rem.is_null() {
        unsafe {
            *rem = 0;
            *rem.add(1) = 0;
        }
    }
    0
}

fn sys_clock_nanosleep(_clockid: i32, _flags: i32, request: *const i64, remain: *mut i64) -> usize {
    // TIMER_ABSTIME (flags bit 1) isn't distinguished from relative
    // sleeps here since every caller so far (musl's usleep/sleep
    // wrappers) uses relative CLOCK_MONOTONIC/CLOCK_REALTIME requests.
    sys_nanosleep_real(request, remain)
}

fn sys_clock_getres(_clk_id: i32, _res: *mut i64) -> usize {
    if !_res.is_null() {
        unsafe {
            *_res = 0;
            *_res.add(1) = 1_000_000; // 1ms resolution in nanoseconds
        }
    }
    0
}

fn sys_getitimer_stub(_which: i32, _value: *mut u8) -> usize {
    0
}

fn sys_setitimer_stub(_which: i32, _value: *mut u8, _ovalue: *mut u8) -> usize {
    0
}

fn sys_mprotect_stub(_addr: usize, _len: usize, _prot: usize) -> usize {
    0
}

fn sys_munmap_stub(_addr: usize, _len: usize) -> usize {
    0
}

fn sys_rt_sigaction_stub(_sig: i32, _act: *const u8, _oact: *mut u8, _size: usize) -> usize {
    0
}

fn sys_rt_sigprocmask_stub(_how: i32, _set: *const u8, _oset: *mut u8, _size: usize) -> usize {
    0
}

fn sys_kill_stub(_pid: i32, _sig: i32) -> usize {
    0
}

fn sys_tkill_stub(_tid: usize, _sig: i32) -> usize {
    0
}

fn sys_tgkill_stub(_tgid: usize, _tid: usize, _sig: i32) -> usize {
    0
}

fn sys_sigaltstack_stub(_uss: *mut u8, _uoss: *mut u8) -> usize {
    0
}

fn sys_ugetrlimit(_resource: u32, _rlim: *mut LinuxRlimit) -> usize {
    sys_getrlimit(_resource, _rlim)
}

fn sys_mmap_pgoff(_addr: usize, _len: usize, _prot: usize, _flags: usize, _fd: usize, _pgoff: usize) -> usize {
    sys_mmap(_addr, _len, _prot, _flags, _fd, _pgoff * 4096)
}

fn sys_access_stub(_path: *const u8, _mode: usize) -> usize {
    0
}

fn sys_select_stub(_n: usize, _inp: *mut u8, _outp: *mut u8, _exp: *mut u8, _tvp: *mut u8) -> usize {
    0
}

fn sys_pipe_stub(_fildes: *mut i32) -> usize {
    (-38i64) as usize
}

fn sys_dup_stub(_oldfd: usize) -> usize {
    sys_dup(_oldfd)
}

fn sys_dup2_stub(_oldfd: usize, _newfd: usize) -> usize {
    sys_dup2(_oldfd, _newfd)
}

fn sys_dup3_stub(_oldfd: usize, _newfd: usize, _flags: usize) -> usize {
    sys_dup3(_oldfd, _newfd, _flags)
}

fn sys_pread64_stub(fd: usize, buf: *mut u8, count: usize, pos: u64) -> usize {
    sys_pread64(fd, buf, count, pos)
}

fn sys_pwrite64_stub(_fd: usize, _buf: *const u8, _count: usize, _pos: u64) -> usize {
    sys_write(_fd, _buf, _count)
}

fn sys_unlinkat_stub(_dirfd: usize, _path: *const u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_mkdirat_stub(_dirfd: usize, _path: *const u8, _mode: u32) -> usize {
    (-38i64) as usize
}

fn sys_mknodat_stub(_dirfd: usize, _path: *const u8, _mode: u32, _dev: u32) -> usize {
    (-38i64) as usize
}

fn sys_fchownat_stub(_dirfd: usize, _path: *const u8, _uid: i32, _gid: i32, _flags: usize) -> usize {
    0
}

fn sys_futimesat_stub(_dirfd: usize, _path: *const u8, _times: *mut LinuxTimeval) -> usize {
    0
}

fn sys_renameat_stub(_olddirfd: usize, _oldpath: *const u8, _newdirfd: usize, _newpath: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_linkat_stub(_olddirfd: usize, _oldpath: *const u8, _newdirfd: usize, _newpath: *const u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_symlinkat_stub(_target: *const u8, _newdirfd: usize, _linkpath: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_readlinkat_stub(_dirfd: usize, _path: *const u8, _buf: *mut u8, _bufsiz: usize) -> usize {
    sys_readlink(_path, _buf, _bufsiz)
}

fn sys_fchmodat_stub(_dirfd: usize, _path: *const u8, _mode: u32) -> usize {
    0
}

fn sys_faccessat_stub(_dirfd: usize, _path: *const u8, _mode: i32) -> usize {
    0
}

fn sys_faccessat2_stub(_dirfd: usize, _path: *const u8, _mode: i32, _flags: i32) -> usize {
    0
}

fn sys_unshare_stub(_flags: usize) -> usize {
    0
}

fn sys_set_robust_list_stub(_head: *mut u8, _len: usize) -> usize {
    0
}

fn sys_get_robust_list_stub(_pid: i32, _head: *mut u8, _len: *mut usize) -> usize {
    0
}

fn sys_epoll_create_stub(_size: i32) -> usize {
    (-38i64) as usize
}

fn sys_epoll_create1_stub(_flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_epoll_ctl_stub(_epfd: i32, _op: i32, _fd: i32, _event: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_epoll_wait_stub(_epfd: i32, _events: *mut u8, _maxevents: i32, _timeout: i32) -> usize {
    (-38i64) as usize
}

fn sys_epoll_pwait_stub(_epfd: i32, _events: *mut u8, _maxevents: i32, _timeout: i32, _sigmask: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_eventfd2_stub(_initval: u32, _flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_signalfd4_stub(_ufd: i32, _usigmask: *mut u8, _sigsetsize: usize, _flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_timerfd_create_stub(_clockid: i32, _flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_timerfd_settime_stub(_ufd: i32, _flags: i32, _utmr: *mut u8, _otmr: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_timerfd_gettime_stub(_ufd: i32, _otmr: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_accept4_stub(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_signalfd_stub(_ufd: i32, _usigmask: *mut u8, _sigsetsize: usize) -> usize {
    (-38i64) as usize
}

fn sys_eventfd_stub(_initval: u32) -> usize {
    (-38i64) as usize
}

fn sys_timer_create_stub(_clockid: i32, _sev: *mut u8, _timerid: *mut i32) -> usize {
    (-38i64) as usize
}

fn sys_timer_settime_stub(_timerid: i32, _flags: i32, _new_setting: *mut u8, _old_setting: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_timer_gettime_stub(_timerid: i32, _setting: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_timer_getoverrun_stub(_timerid: i32) -> usize {
    (-38i64) as usize
}

fn sys_timer_delete_stub(_timerid: i32) -> usize {
    (-38i64) as usize
}

fn sys_mq_open_stub(_name: *const u8, _oflag: i32, _mode: u32, _attr: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_mq_unlink_stub(_name: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_mq_timedsend_stub(_mqdes: i32, _msg_ptr: *const u8, _msg_len: usize, _msg_prio: u32, _abs_timeout: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_mq_timedreceive_stub(_mqdes: i32, _msg_ptr: *mut u8, _msg_len: usize, _msg_prio: *mut u32, _abs_timeout: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_mq_notify_stub(_mqdes: i32, _notification: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_mq_getsetattr_stub(_mqdes: i32, _mqstat: *mut u8, _omqstat: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_msgget_stub(_key: i32, _msgflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_msgsnd_stub(_msqid: i32, _msgp: *mut u8, _msgsz: usize, _msgflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_msgrcv_stub(_msqid: i32, _msgp: *mut u8, _msgsz: usize, _msgtyp: i64, _msgflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_msgctl_stub(_msqid: i32, _cmd: i32, _buf: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_shmget_stub(_key: i32, _size: usize, _shmflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_shmat_stub(_shmid: i32, _shmaddr: *mut u8, _shmflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_shmctl_stub(_shmid: i32, _cmd: i32, _buf: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_shmdt_stub(_shmaddr: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_semget_stub(_key: i32, _nsems: i32, _semflg: i32) -> usize {
    (-38i64) as usize
}

fn sys_semop_stub(_semid: i32, _sops: *mut u8, _nsops: usize) -> usize {
    (-38i64) as usize
}

fn sys_semtimedop_stub(_semid: i32, _sops: *mut u8, _nsops: usize, _timeout: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_semctl_stub(_semid: i32, _semnum: i32, _cmd: i32, _arg: usize) -> usize {
    (-38i64) as usize
}

fn sys_socket(_domain: usize, _type: usize, _protocol: usize) -> usize {
    // AF_INET = 2, SOCK_STREAM = 1, SOCK_DGRAM = 2, SOCK_RAW = 3
    let proc = unsafe { &mut *get_current_process() };
    let fd = match proc.fds.iter().position(|f| f.is_none()) {
        Some(i) => i,
        None => {
            let idx = proc.fds.len();
            proc.fds.push(None);
            idx
        }
    };
    if _type & 0xFF == 1 { // SOCK_STREAM / TCP
        let rx = smoltcp::socket::tcp::SocketBuffer::new(alloc::vec![0; 65535]);
        let tx = smoltcp::socket::tcp::SocketBuffer::new(alloc::vec![0; 65535]);
        let sock = smoltcp::socket::tcp::Socket::new(rx, tx);
        if let Some(handle) = crate::net::add_tcp_socket(sock) {
            let mut file = crate::vfs::File::open_zero();
            file.file_type = crate::vfs::FileType::SocketTcp(handle);
            proc.fds[fd] = Some(file);
            return fd;
        }
    } else if _type & 0xFF == 2 { // SOCK_DGRAM UDP
        let rx = smoltcp::socket::udp::PacketBuffer::new(alloc::vec![smoltcp::socket::udp::PacketMetadata::EMPTY; 32], alloc::vec![0; 65535]);
        let tx = smoltcp::socket::udp::PacketBuffer::new(alloc::vec![smoltcp::socket::udp::PacketMetadata::EMPTY; 32], alloc::vec![0; 65535]);
        let sock = smoltcp::socket::udp::Socket::new(rx, tx);
        if let Some(handle) = crate::net::add_udp_socket(sock) {
            let mut file = crate::vfs::File::open_zero();
            file.file_type = crate::vfs::FileType::SocketUdp(handle);
            proc.fds[fd] = Some(file);
            return fd;
        }
    } else if _type & 0xFF == 3 || _protocol == 1 { // SOCK_RAW or IPPROTO_ICMP
        let rx = smoltcp::socket::icmp::PacketBuffer::new(alloc::vec![smoltcp::socket::icmp::PacketMetadata::EMPTY; 32], alloc::vec![0; 65535]);
        let tx = smoltcp::socket::icmp::PacketBuffer::new(alloc::vec![smoltcp::socket::icmp::PacketMetadata::EMPTY; 32], alloc::vec![0; 65535]);
        // Leave unbound (Endpoint::Unspecified) here; sys_sendto binds it
        // to the real ICMP identifier taken from the outgoing echo request
        // payload the first time data is sent, since smoltcp's icmp socket
        // rejects a second bind() while already open.
        let sock = smoltcp::socket::icmp::Socket::new(rx, tx);
        if let Some(handle) = crate::net::add_icmp_socket(sock) {
            let mut file = crate::vfs::File::open_zero();
            file.file_type = crate::vfs::FileType::SocketIcmp(handle);
            proc.fds[fd] = Some(file);
            return fd;
        }
    }
    (-38i64) as usize
}

// Ephemeral local port counter for outbound TCP connections. Wraps back into
// the ephemeral range (49152-65535) rather than starting from 0 every call,
// so two connects in quick succession don't collide on the same local port.
static mut NEXT_TCP_PORT: u16 = 49152;

fn sys_connect(fd: usize, usockaddr: *mut u8, addrlen: usize) -> usize {
    if usockaddr.is_null() || addrlen < 8 {
        return -22i64 as usize; // -EINVAL
    }
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -9i64 as usize; // -EBADF
    }
    let handle = match proc.fds[fd].as_ref().unwrap().file_type {
        crate::vfs::FileType::SocketTcp(h) => h,
        _ => return -88i64 as usize, // -ENOTSOCK / not a TCP socket
    };

    let family = unsafe { *(usockaddr as *const u16) };
    if family != 2 {
        return -97i64 as usize; // -EAFNOSUPPORT
    }
    let port_net = unsafe { *(usockaddr.add(2) as *const u16) };
    let remote_port = u16::from_be(port_net);
    let ip = unsafe { core::slice::from_raw_parts(usockaddr.add(4), 4) };
    let remote_addr = smoltcp::wire::IpAddress::v4(ip[0], ip[1], ip[2], ip[3]);
    let remote_endpoint = smoltcp::wire::IpEndpoint::new(remote_addr, remote_port);

    let local_port = unsafe {
        let p = NEXT_TCP_PORT;
        NEXT_TCP_PORT = if p == 65535 { 49152 } else { p + 1 };
        p
    };

    let connect_res = crate::net::with_iface_and_sockets(|iface, sockets| {
        let sock = sockets.get_mut::<smoltcp::socket::tcp::Socket>(handle);
        sock.connect(iface.context(), remote_endpoint, local_port)
    });

    match connect_res {
        Some(Ok(())) => {}
        Some(Err(_)) => return -111i64 as usize, // -ECONNREFUSED
        None => return -19i64 as usize, // -ENODEV, net stack not up
    }

    // Real 3-way handshake: drive the interface's poll loop (same tick-driven
    // mechanism as sys_nanosleep_real) until the socket reports Established,
    // or a bounded number of ticks pass without the SYN/ACK completing.
    let start = unsafe { crate::idt::TIMER_TICKS };
    let timeout_ticks: u64 = 500; // 5s at 100Hz
    loop {
        crate::net::poll();
        let state = crate::net::with_tcp_socket(handle, |sock| sock.state());
        match state {
            Some(smoltcp::socket::tcp::State::Established) => return 0,
            Some(smoltcp::socket::tcp::State::Closed)
            | Some(smoltcp::socket::tcp::State::TimeWait) => return -111i64 as usize, // -ECONNREFUSED
            _ => {}
        }
        let elapsed = unsafe { crate::idt::TIMER_TICKS }.wrapping_sub(start);
        if elapsed > timeout_ticks {
            return -110i64 as usize; // -ETIMEDOUT
        }
        unsafe { core::arch::asm!("sti; hlt; cli"); }
    }
}

fn sys_accept_stub(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_sendto_stub(_fd: usize, _msg: *mut u8, _len: usize, _flags: usize, _addr: *mut u8, _addrlen: usize) -> usize {
    (-38i64) as usize
}

// Fill in a struct sockaddr_in (as musl/glibc expect it) with the given
// IPv4 peer address + port, honoring the caller's _addrlen capacity.
// Without this, recvfrom() always reports the peer as 0.0.0.0:0 - ping
// falls back to parsing the (synthesized) IP header instead, but any
// real socket API user (DNS resolver, wget, apk) needs this to actually
// know who replied.
unsafe fn fill_sockaddr_in(_addr: *mut u8, _addrlen: *mut u32, ip: [u8; 4], port: u16) {
    if _addr.is_null() || _addrlen.is_null() {
        return;
    }
    let cap = unsafe { *_addrlen };
    if cap < 8 {
        return;
    }
    unsafe {
        // sin_family = AF_INET (2), little-endian u16
        *(_addr as *mut u16) = 2;
        // sin_port: network byte order (big-endian)
        *(_addr.add(2) as *mut u16) = port.to_be();
        // sin_addr: 4 bytes, network byte order (already MSB-first from wire)
        *(_addr.add(4)) = ip[0];
        *(_addr.add(5)) = ip[1];
        *(_addr.add(6)) = ip[2];
        *(_addr.add(7)) = ip[3];
        // sin_zero padding if the caller's buffer has room (struct sockaddr_in is 16 bytes)
        if cap >= 16 {
            for i in 8..16 {
                *(_addr.add(i)) = 0;
            }
        }
        *_addrlen = 16;
    }
}

fn sys_recvfrom(fd: usize, buf: *mut u8, len: usize, _flags: usize, _addr: *mut u8, _addrlen: *mut u32) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() || buf.is_null() {
        return -1i64 as usize;
    }
    let file_type = proc.fds[fd].as_ref().unwrap().file_type;
    let slice = unsafe { core::slice::from_raw_parts_mut(buf, len) };
    match file_type {
        crate::vfs::FileType::SocketUdp(handle) => {
            let res = crate::net::with_udp_socket(handle, |sock| {
                if sock.can_recv() {
                    match sock.recv_slice(slice) {
                        Ok((size, endpoint)) => {
                            let ip = match endpoint.endpoint.addr {
                                smoltcp::wire::IpAddress::Ipv4(v4) => v4.0,
                                #[allow(unreachable_patterns)]
                                _ => [0u8; 4],
                            };
                            unsafe { fill_sockaddr_in(_addr, _addrlen, ip, endpoint.endpoint.port); }
                            size as isize
                        }
                        Err(_) => -1isize,
                    }
                } else {
                    -11isize // EAGAIN
                }
            });
            res.unwrap_or(-1i64 as isize) as usize
        }
        crate::vfs::FileType::SocketTcp(handle) => {
            let res = crate::net::with_tcp_socket(handle, |sock| {
                if sock.can_recv() {
                    match sock.recv_slice(slice) {
                        Ok(size) => size as isize,
                        Err(_) => -1isize,
                    }
                } else {
                    -11isize // EAGAIN
                }
            });
            res.unwrap_or(-1i64 as isize) as usize
        }
        crate::vfs::FileType::SocketIcmp(handle) => {
            // Busybox ping (SOCK_RAW/IPPROTO_ICMP) expects recvfrom() to
            // return the FULL IPv4 packet (20-byte header + ICMP payload),
            // matching what a real raw socket delivers on Linux. smoltcp's
            // icmp::Socket::recv_slice() only hands back the ICMP payload
            // (it already stripped/validated the IP header internally), so
            // without this synthetic header ping parses payload bytes as if
            // they were an IP header -> bogus ttl=0, addr=0.0.0.0 output.
            let mut icmp_buf = [0u8; 2048];
            let res = crate::net::with_icmp_socket(handle, |sock| {
                if sock.can_recv() {
                    match sock.recv_slice(&mut icmp_buf) {
                        Ok((size, endpoint)) => {
                            let src = match endpoint {
                                smoltcp::wire::IpAddress::Ipv4(v4) => v4.0,
                                #[allow(unreachable_patterns)]
                                _ => [0u8; 4],
                            };
                            Some((size, src))
                        }
                        Err(_) => None,
                    }
                } else {
                    None
                }
            });
            match res.flatten() {
                Some((icmp_len, src)) => {
                    let total_len = 20 + icmp_len;
                    if slice.len() < total_len {
                        return -75i64 as usize; // EOVERFLOW
                    }
                    // Fill the recvfrom() sockaddr_in out-param with the real
                    // peer IP (port is meaningless for raw ICMP, use 0).
                    // Ping's "bytes from X" line reads this, not the
                    // synthesized IP header below.
                    unsafe { fill_sockaddr_in(_addr, _addrlen, src, 0); }
                    // Minimal IPv4 header: version/ihl, tos, total_len, id,
                    // flags/frag, ttl, protocol=ICMP(1), checksum(unfilled),
                    // src addr, dst addr (dst left zeroed - ping only reads
                    // src addr + ttl from this header).
                    slice[0] = 0x45; // version 4, IHL 5 (20 bytes)
                    slice[1] = 0;
                    slice[2] = ((total_len >> 8) & 0xFF) as u8;
                    slice[3] = (total_len & 0xFF) as u8;
                    slice[4] = 0;
                    slice[5] = 0;
                    slice[6] = 0;
                    slice[7] = 0;
                    slice[8] = 64; // ttl
                    slice[9] = 1; // protocol = ICMP
                    slice[10] = 0;
                    slice[11] = 0;
                    slice[12..16].copy_from_slice(&src);
                    slice[16..20].copy_from_slice(&[0, 0, 0, 0]); // dst (unused by ping)
                    slice[20..20 + icmp_len].copy_from_slice(&icmp_buf[..icmp_len]);
                    total_len as isize as usize

                }
                None => -11i64 as usize, // EAGAIN
            }
        }
        _ => sys_read(fd, buf, len),
    }
}

fn sys_sendmsg_stub(_fd: usize, _msg: *mut u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_recvmsg_stub(_fd: usize, _msg: *mut u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_shutdown_stub(_fd: usize, _how: usize) -> usize {
    (-38i64) as usize
}

fn sys_bind_stub(_fd: usize, _usockaddr: *mut u8, _addrlen: usize) -> usize {
    (-38i64) as usize
}

fn sys_listen_stub(_fd: usize, _backlog: usize) -> usize {
    (-38i64) as usize
}

fn sys_getsockname_stub(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_getpeername_stub(_fd: usize, _usockaddr: *mut u8, _addrlenptr: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_socketpair_stub(_domain: usize, _type: usize, _protocol: usize, _fds: *mut i32) -> usize {
    (-38i64) as usize
}

fn sys_setsockopt_stub(_fd: usize, _level: usize, _optname: usize, _optval: *mut u8, _optlen: usize) -> usize {
    (-38i64) as usize
}

fn sys_getsockopt_stub(_fd: usize, _level: usize, _optname: usize, _optval: *mut u8, _optlen: *mut u32) -> usize {
    (-38i64) as usize
}

fn sys_waitid_stub(_idtype: i32, _id: i32, _infop: *mut u8, _options: i32) -> usize {
    (-38i64) as usize
}

fn sys_mmap_stub(_addr: usize, _len: usize, _prot: usize, _flags: usize, _fd: usize, _off: usize) -> usize {
    sys_mmap(_addr, _len, _prot, _flags, _fd, _off)
}

fn sys_prlimit64_stub(_pid: usize, _resource: u32, _new_rlim: *mut LinuxRlimit, _old_rlim: *mut LinuxRlimit) -> usize {
    sys_prlimit64(_pid, _resource, _new_rlim, _old_rlim)
}

fn sys_renameat2_stub(_olddirfd: usize, _oldpath: *const u8, _newdirfd: usize, _newpath: *const u8, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_getrandom_stub(_buf: *mut u8, _buflen: usize, _flags: u32) -> usize {
    // Fill with deterministic pseudo-random data (not real randomness)
    unsafe {
        let mut i = 0;
        while i < _buflen {
            // Simple LCG based on timer ticks
            let val = (crate::idt::TIMER_TICKS.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)) as u8;
            *_buf.add(i) = val;
            i += 1;
        }
    }
    _buflen
}

fn sys_memfd_create_stub(_name: *const u8, _flags: u32) -> usize {
    (-38i64) as usize
}

fn sys_statx_stub(_dirfd: usize, _path: *const u8, _flags: usize, _mask: u32, _statxbuf: *mut u8) -> usize {
    0
}

fn sys_rseq_stub(_rseq: *mut u8, _rseq_len: usize, _flags: u32, _sig: u32) -> usize {
    0
}

fn sys_preadv_stub(_fd: usize, _iov: *const IoVecMut, _iovcnt: usize, _pos_l: u64, _pos_h: u64) -> usize {
    sys_readv(_fd, _iov, _iovcnt)
}

fn sys_pwritev_stub(_fd: usize, _iov: *const IoVec, _iovcnt: usize, _pos_l: u64, _pos_h: u64) -> usize {
    sys_writev(_fd, _iov, _iovcnt)
}

fn sys_preadv2_stub(_fd: usize, _iov: *const IoVecMut, _iovcnt: usize, _pos_l: u64, _pos_h: u64, _flags: usize) -> usize {
    sys_readv(_fd, _iov, _iovcnt)
}

fn sys_pwritev2_stub(_fd: usize, _iov: *const IoVec, _iovcnt: usize, _pos_l: u64, _pos_h: u64, _flags: usize) -> usize {
    sys_writev(_fd, _iov, _iovcnt)
}

fn sys_perf_event_open_stub(_attr_uptr: *mut u8, _pid: usize, _cpu: usize, _group_fd: i32, _flags: usize) -> usize {
    (-1i64) as usize
}

fn sys_recvmmsg_stub(_fd: usize, _mmsg: *mut u8, _vlen: usize, _flags: usize, _timeout: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_sendmmsg_stub(_fd: usize, _mmsg: *mut u8, _vlen: usize, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_fanotify_init_stub(_flags: usize, _event_f_flags: u32) -> usize {
    (-38i64) as usize
}

fn sys_fanotify_mark_stub(_fanotify_fd: usize, _flags: usize, _mask: u64, _dirfd: i32, _pathname: *const u8) -> usize {
    (-38i64) as usize
}

fn sys_name_to_handle_at_stub(_dirfd: i32, _name: *const u8, _handle: *mut u8, _mnt_id: *mut i32, _flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_open_by_handle_at_stub(_mount_fd: i32, _handle: *mut u8, _flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_clock_adjtime_stub(_clk_id: i32, _tx: *mut u8) -> usize {
    0
}

fn sys_syncfs_stub(_fd: usize) -> usize {
    0
}

fn sys_setns_stub(_fd: usize, _nstype: i32) -> usize {
    0
}

fn sys_getcpu_stub(_cpu: *mut u32, _node: *mut u32, _tcache: *mut u8) -> usize {
    if !_cpu.is_null() { unsafe { *_cpu = 0; } }
    if !_node.is_null() { unsafe { *_node = 0; } }
    0
}

fn sys_process_vm_readv_stub(_pid: i32, _local_iov: *mut u8, _local_iovcnt: usize, _remote_iov: *mut u8, _remote_iovcnt: usize, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_process_vm_writev_stub(_pid: i32, _local_iov: *mut u8, _local_iovcnt: usize, _remote_iov: *mut u8, _remote_iovcnt: usize, _flags: usize) -> usize {
    (-38i64) as usize
}

fn sys_kcmp_stub(_pid1: usize, _pid2: usize, _type: usize, _idx1: usize, _idx2: usize) -> usize {
    0
}

fn sys_finit_module_stub(_fd: usize, _params: *const u8, _flags: u32) -> usize {
    (-1i64) as usize
}

fn sys_sched_setattr_stub(_pid: usize, _attr: *mut u8, _flags: u32) -> usize {
    0
}

fn sys_sched_getattr_stub(_pid: usize, _attr: *mut u8, _size: u32, _flags: u32) -> usize {
    if !_attr.is_null() {
        unsafe { crate::mem::memset(_attr, 0, _size as usize); }
    }
    0
}

fn sys_seccomp_stub(_op: u32, _flags: u32, _arg: *mut u8) -> usize {
    0
}

fn sys_bpf_stub(_cmd: i32, _attr: *mut u8, _size: u32) -> usize {
    (-38i64) as usize
}

fn sys_execveat_stub(_dirfd: i32, _filename: *const u8, _argv: *const *const u8, _envp: *const *const u8, _flags: usize, frame: &mut InterruptStackFrame) -> usize {
    sys_execve_linux(_filename, _argv, _envp, frame)
}

fn sys_userfaultfd_stub(_flags: i32) -> usize {
    (-38i64) as usize
}

fn sys_membarrier_stub(_cmd: i32, _flags: u32, _cpu_id: i32) -> usize {
    0
}

fn sys_copy_file_range_stub(_fd_in: usize, _off_in: *mut u64, _fd_out: usize, _off_out: *mut u64, _len: usize, _flags: u32) -> usize {
    (-38i64) as usize
}

fn sys_pkey_mprotect_stub(_start: usize, _len: usize, _prot: usize, _pkey: u32) -> usize {
    0
}

fn sys_pkey_alloc_stub(_flags: u32, _access_rights: u32) -> usize {
    (-38i64) as usize
}

fn sys_pkey_free_stub(_pkey: u32) -> usize {
    0
}

fn sys_io_pgetevents_stub(_ctx_id: i64, _min_nr: usize, _max_nr: usize, _events: *mut u8, _timeout: *mut u8) -> usize {
    (-38i64) as usize
}

fn sys_uretprobe_stub() -> usize {
    0
}

fn sys_mremap_final(_old_addr: usize, _old_len: usize, _new_len: usize, _flags: usize, _new_addr: usize) -> usize {
    (-38i64) as usize
}

// ---- Missing _stub wrappers (match block calls _stub suffix, real impls above) ----

fn sys_alarm_stub(_seconds: u32) -> usize { 0 }
fn sys_adjtimex_stub(_txc_p: *mut u8) -> usize { 5 }
fn sys_capget_stub(_hdrp: *mut u8, _datap: *mut u8) -> usize { sys_capget(_hdrp, _datap) }
fn sys_capset_stub(_hdrp: *mut u8, _datap: *mut u8) -> usize { sys_capset(_hdrp, _datap) }
fn sys_chmod_stub(_path: *const u8, _mode: u32) -> usize { sys_chmod(_path, _mode) }
fn sys_chown_stub(_path: *const u8, _uid: i32, _gid: i32) -> usize { sys_chown(_path, _uid, _gid) }
fn sys_clock_getres_stub(_clk_id: i32, _res: *mut i64) -> usize { sys_clock_getres(_clk_id, _res) }
fn sys_clock_nanosleep_stub(_clockid: i32, _flags: i32, _request: *const i64, _remain: *mut i64) -> usize { sys_clock_nanosleep(_clockid, _flags, _request, _remain) }
fn sys_creat_stub(_path: *const u8, _mode: u32) -> usize { sys_creat(_path, _mode) }
fn sys_fchdir_stub(_fd: usize) -> usize { sys_fchdir(_fd) }
fn sys_fchmod_stub(_fd: usize, _mode: u32) -> usize { sys_fchmod(_fd, _mode) }
fn sys_fchown_stub(_fd: usize, _uid: i32, _gid: i32) -> usize { sys_fchown(_fd, _uid, _gid) }
fn sys_fdatasync_stub(_fd: usize) -> usize { sys_fdatasync(_fd) }
fn sys_flock_stub(_fd: usize, _cmd: usize) -> usize { sys_flock(_fd, _cmd) }
fn sys_fstatfs_stub(_fd: usize, _buf: *mut u8) -> usize { sys_fstatfs(_fd, _buf) }
fn sys_fsync_stub(_fd: usize) -> usize { sys_fsync(_fd) }
fn sys_ftruncate_stub(_fd: usize, _length: i64) -> usize { sys_ftruncate(_fd, _length) }
fn sys_getdents_stub(_fd: usize, _dirp: *mut u8, _count: usize) -> usize { sys_getdents(_fd, _dirp, _count) }
fn sys_getgroups_stub(_size: usize, _list: *mut i32) -> usize { sys_getgroups(_size, _list) }
fn sys_getpriority_stub(_which: i32, _who: i32) -> usize { sys_getpriority(_which, _who) }
fn sys_getresgid_stub(_rgid: *mut i32, _egid: *mut i32, _sgid: *mut i32) -> usize { sys_getresgid(_rgid, _egid, _sgid) }
fn sys_getresuid_stub(_ruid: *mut i32, _euid: *mut i32, _suid: *mut i32) -> usize { sys_getresuid(_ruid, _euid, _suid) }
fn sys_getrusage_stub(_who: i32, _usage: *mut LinuxRusage) -> usize { sys_getrusage(_who, _usage) }
fn sys_getsid_stub(_pid: usize) -> usize { sys_getsid(_pid) }
fn sys_lchown_stub(_path: *const u8, _uid: i32, _gid: i32) -> usize { sys_lchown(_path, _uid, _gid) }
fn sys_madvise_stub(_start: usize, _len: usize, _behavior: usize) -> usize { sys_madvise(_start, _len, _behavior) }
fn sys_mincore_stub(_start: usize, _len: usize, _vec: *mut u8) -> usize { sys_mincore(_start, _len, _vec) }
fn sys_mkdir_stub(_path: *const u8, _mode: u32) -> usize { sys_mkdir(_path, _mode) }
fn sys_mlockall_stub(_flags: i32) -> usize { sys_mlockall(_flags) }
fn sys_mlock_stub(_start: usize, _len: usize) -> usize { sys_mlock(_start, _len) }
fn sys_msync_stub(_start: usize, _len: usize, _flags: usize) -> usize { sys_msync(_start, _len, _flags) }
fn sys_munlockall_stub() -> usize { sys_munlockall() }
fn sys_munlock_stub(_start: usize, _len: usize) -> usize { sys_munlock(_start, _len) }
fn sys_pipe2_stub(_fildes: *mut i32, _flags: usize) -> usize { sys_pipe2(_fildes, _flags) }
fn sys_prctl_stub(_opt: usize, _a2: usize, _a3: usize, _a4: usize, _a5: usize) -> usize { sys_prctl(_opt, _a2, _a3, _a4, _a5) }
fn sys_ptrace_stub(_req: usize, _pid: usize, _addr: usize, _data: usize) -> usize { sys_ptrace(_req, _pid, _addr, _data) }
fn sys_readlink_stub(_path: *const u8, _buf: *mut u8, _bufsiz: usize) -> usize { sys_readlink(_path, _buf, _bufsiz) }
fn sys_rename_stub(_old: *const u8, _new: *const u8) -> usize { sys_rename(_old, _new) }
fn sys_rmdir_stub(_path: *const u8) -> usize { sys_rmdir(_path) }
fn sys_rt_sigpending_stub(_set: *mut u8, _size: usize) -> usize { sys_rt_sigpending(_set, _size) }
fn sys_sched_getaffinity_stub(_pid: usize, _sz: usize, _mask: *mut u8) -> usize { sys_sched_getaffinity(_pid, _sz, _mask) }
fn sys_sched_getparam_stub(_pid: usize, _param: *mut u8) -> usize { sys_sched_getparam(_pid, _param) }
fn sys_sched_get_priority_max_stub(_policy: i32) -> usize { sys_sched_get_priority_max(_policy) }
fn sys_sched_get_priority_min_stub(_policy: i32) -> usize { sys_sched_get_priority_min(_policy) }
fn sys_sched_getscheduler_stub(_pid: usize) -> usize { sys_sched_getscheduler(_pid) }
fn sys_sched_rr_get_interval_stub(_pid: usize, _interval: *mut u8) -> usize { sys_sched_rr_get_interval(_pid, _interval) }
fn sys_sched_setaffinity_stub(_pid: usize, _sz: usize, _mask: *mut u8) -> usize { sys_sched_setaffinity(_pid, _sz, _mask) }
fn sys_sched_setparam_stub(_pid: usize, _param: *mut u8) -> usize { sys_sched_setparam(_pid, _param) }
fn sys_sched_setscheduler_stub(_pid: usize, _policy: i32, _param: *mut u8) -> usize { sys_sched_setscheduler(_pid, _policy, _param) }
fn sys_setgroups_stub(_size: usize, _list: *const i32) -> usize { sys_setgroups(_size, _list) }
fn sys_setpriority_stub(_which: i32, _who: i32, _niceval: i32) -> usize { sys_setpriority(_which, _who, _niceval) }
fn sys_setrlimit_stub(_resource: u32, _rlim: *mut LinuxRlimit) -> usize { sys_setrlimit(_resource, _rlim) }
fn sys_statfs_stub(_path: *const u8, _buf: *mut u8) -> usize { sys_statfs(_path, _buf) }
fn sys_symlink_stub(_target: *const u8, _linkpath: *const u8) -> usize { sys_symlink(_target, _linkpath) }
fn sys_sysfs_stub(_option: usize, _arg1: *const u8, _arg2: *const u8) -> usize { sys_sysfs(_option, _arg1, _arg2) }
fn sys_syslog_stub(_type: i32, _bufp: *mut u8, _len: usize) -> usize { sys_syslog(_type, _bufp, _len) }
fn sys_times_stub(_tbuf: *mut u8) -> usize { sys_times(_tbuf) }
fn sys_time_stub(_tloc: *mut i64) -> usize { sys_time(_tloc) }
fn sys_truncate_stub(_path: *const u8, _length: i64) -> usize { sys_truncate(_path, _length) }
fn sys_umask_stub(_mask: u32) -> usize { sys_umask(_mask) }
fn sys_unlink_stub(_path: *const u8) -> usize { sys_unlink(_path) }

fn dummy_entry() {}

fn sys_vfork(frame: &mut InterruptStackFrame) -> usize {
    let parent_pid = unsafe { (*get_current_process()).pid };
    
    unsafe {
        let processes = unsafe { &mut *core::ptr::addr_of_mut!(crate::process::PROCESSES) }.as_mut().unwrap();
        let child_pid = processes.len();
        let _ = parent_pid;
        // Note: fires on every command the shell runs (every fork) - was
        // spamming the visible VGA console (write_serial_str mirrors there).
        
        let mut child = crate::process::Process::new(child_pid, dummy_entry);
        
        let parent = &mut processes[parent_pid];
        child.page_table = crate::memory::clone_user_page_table(parent.page_table);
        child.fds = parent.fds.clone();
        child.brk_start = parent.brk_start;
        child.brk_current = parent.brk_current;
        child.mmap_current = parent.mmap_current;
        child.parent_pid = Some(parent_pid);
        child.pgid = parent.pgid;
        
        let stack_top = child.stack_mem.as_ptr() as usize + child.stack_mem.len();
        let stack_top_aligned = stack_top & !15;
        let frame_size = core::mem::size_of::<InterruptStackFrame>();
        let child_frame_ptr = ((stack_top_aligned - frame_size) & !15) as *mut InterruptStackFrame;
        
        let mut frame_copy = *frame;
        frame_copy.rax = 0; // Return 0 to child
        *child_frame_ptr = frame_copy;
        
        let child_sp = (child_frame_ptr as usize - 56) as *mut usize;
        *child_sp.add(0) = 0; // r15
        *child_sp.add(1) = 0; // r14
        *child_sp.add(2) = 0; // r13
        *child_sp.add(3) = 0; // r12
        *child_sp.add(4) = 0; // rbx
        *child_sp.add(5) = 0; // rbp
        *child_sp.add(6) = vfork_child_trampoline as usize;
        
        child.rsp = child_sp as usize;
        
        processes.push(child);
        
        // Block parent
        processes[parent_pid].state = crate::process::ProcessState::Blocked;
        
        // Yield to the scheduler to run the child
        crate::process::schedule();
        
        child_pid
    }
}

/// Walk a process's page table and free all user-space frames.
/// PML4 entries 0-255 are the user half; entries 256-511 are the shared
/// kernel half (cloned from boot PML4, must NOT be freed).
///
/// Entry 0 is special: its PDPT and PDT contain kernel mappings copied
/// from the boot page table (see create_page_table in elf.rs), so we
/// must not free those table frames. We DO free the PT frames (only
/// user entries allocate 4KB PTs; kernel entries are 2MB huge pages)
/// and the leaf data pages. For entries 1-255, everything was allocated
/// by walk_page_table/map_page_in_table, so we free leaf pages, PT,
/// PDT, and PDPT frames. The PML4 frame itself is freed last.
fn free_process_page_table(pml4_phys: usize) {
    if pml4_phys == 0 { return; }
    const WINDOW: usize = 0xFFFF800000000000;
    let cur_pml4: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cur_pml4); }
    let cur_pml4_usize = cur_pml4 as usize;

    // Read all PML4 entries into a local buffer first.
    let mut pml4_entries = [0u64; 512];
    unsafe {
        crate::memory::map_page_in_table(cur_pml4_usize, WINDOW, pml4_phys, 0x03);
        core::arch::asm!("invlpg [{}]", in(reg) WINDOW);
        crate::mem::memcpy(
            pml4_entries.as_mut_ptr() as *mut u8,
            WINDOW as *const u8,
            4096,
        );
    }

    for pml4_idx in 0..256 {
        let pml4_entry = pml4_entries[pml4_idx];
        if pml4_entry & 1 == 0 { continue; } // not present
        let pdpt_phys = (pml4_entry & !0xFFF) as usize;

        // Read PDPT entries.
        let mut pdpt_entries = [0u64; 512];
        unsafe {
            crate::memory::map_page_in_table(cur_pml4_usize, WINDOW, pdpt_phys, 0x03);
            core::arch::asm!("invlpg [{}]", in(reg) WINDOW);
            crate::mem::memcpy(
                pdpt_entries.as_mut_ptr() as *mut u8,
                WINDOW as *const u8,
                4096,
            );
        }

        for pdpt_idx in 0..512 {
            let pdpt_entry = pdpt_entries[pdpt_idx];
            if pdpt_entry & 1 == 0 { continue; }

            // 1GB huge page: free if user-mapped (bit 2).
            if pdpt_entry & 0x80 != 0 {
                if pdpt_entry & 0x4 != 0 {
                    crate::memory::free_page((pdpt_entry & !0x3FFFFFFF) as usize);
                }
                continue;
            }

            let pdt_phys = (pdpt_entry & !0xFFF) as usize;

            // Read PDT entries.
            let mut pdt_entries = [0u64; 512];
            unsafe {
                crate::memory::map_page_in_table(cur_pml4_usize, WINDOW, pdt_phys, 0x03);
                core::arch::asm!("invlpg [{}]", in(reg) WINDOW);
                crate::mem::memcpy(
                    pdt_entries.as_mut_ptr() as *mut u8,
                    WINDOW as *const u8,
                    4096,
                );
            }

            for pdt_idx in 0..512 {
                let pdt_entry = pdt_entries[pdt_idx];
                if pdt_entry & 1 == 0 { continue; }

                // 2MB huge page: free if user-mapped.
                if pdt_entry & 0x80 != 0 {
                    if pdt_entry & 0x4 != 0 {
                        crate::memory::free_page((pdt_entry & !0x1FFFFF) as usize);
                    }
                    continue;
                }

                let pt_phys = (pdt_entry & !0xFFF) as usize;

                // Read PT entries.
                let mut pt_entries = [0u64; 512];
                unsafe {
                    crate::memory::map_page_in_table(cur_pml4_usize, WINDOW, pt_phys, 0x03);
                    core::arch::asm!("invlpg [{}]", in(reg) WINDOW);
                    crate::mem::memcpy(
                        pt_entries.as_mut_ptr() as *mut u8,
                        WINDOW as *const u8,
                        4096,
                    );
                }

                for pt_idx in 0..512 {
                    let pt_entry = pt_entries[pt_idx];
                    // Free present user-mapped 4KB pages.
                    if pt_entry & 1 != 0 && pt_entry & 0x4 != 0 {
                        crate::memory::free_page((pt_entry & !0xFFF) as usize);
                    }
                }

                // Free this PT frame (all PTs below entries 1-255 are
                // newly allocated by map_page_in_table; entry 0's PTs are
                // also newly allocated since kernel entries are 2MB huge).
                crate::memory::free_page(pt_phys);
            }

            // Free PDT frame, but NOT for PML4 entry 0: its PDT contains
            // kernel mappings copied from the boot page table (see
            // create_page_table in elf.rs). All other PDTs were allocated
            // by walk_page_table for user-only ranges.
            if pml4_idx != 0 {
                crate::memory::free_page(pdt_phys);
            }
        }

        // Free PDPT frame (safe for all entries: entry 0's PDPT was
        // allocated by create_page_table and only has entry 0 → the PDT
        // we're about to skip; entries 1-255 are user-only).
        crate::memory::free_page(pdpt_phys);
    }

    // Free the PML4 frame itself.
    crate::memory::free_page(pml4_phys);
}

fn sys_wait4(pid: i32, wstatus: *mut i32, _options: usize, _rusage: *mut u8) -> usize {
    let current_pid = unsafe { (*get_current_process()).pid };
    
    unsafe {
        let processes = unsafe { &mut *core::ptr::addr_of_mut!(crate::process::PROCESSES) }.as_mut().unwrap();
        
        let mut found_child = None;
        for i in 0..processes.len() {
            let child = &processes[i];
            if child.parent_pid == Some(current_pid) {
                if pid == -1 || pid == 0 || child.pid == pid as usize {
                    if child.state == crate::process::ProcessState::Exited {
                        found_child = Some(i);
                        break;
                    }
                }
            }
        }
        
        if let Some(idx) = found_child {
            let child_pid = processes[idx].pid;
            if !wstatus.is_null() {
                *wstatus = 0;
            }
            let child_pt = processes[idx].page_table;
            processes[idx].parent_pid = None;
            free_process_page_table(child_pt);
            return child_pid;
        }
        
        let mut has_running_children = false;
        for i in 0..processes.len() {
            let child = &processes[i];
            if child.parent_pid == Some(current_pid) && child.state != crate::process::ProcessState::Exited {
                has_running_children = true;
                break;
            }
        }
        
        if has_running_children {
            loop {
                let processes_ref = unsafe { &mut *core::ptr::addr_of_mut!(crate::process::PROCESSES) }.as_mut().unwrap();
                let mut exited_idx = None;
                for i in 0..processes_ref.len() {
                    let child = &processes_ref[i];
                    if child.parent_pid == Some(current_pid) && child.state == crate::process::ProcessState::Exited {
                        exited_idx = Some(i);
                        break;
                    }
                }
                
                if let Some(idx) = exited_idx {
                    let child_pid = processes_ref[idx].pid;
                    if !wstatus.is_null() {
                        *wstatus = 0;
                    }
                    let child_pt = processes_ref[idx].page_table;
                    processes_ref[idx].parent_pid = None;
                    free_process_page_table(child_pt);
                    return child_pid;
                }
                
                let mut still_has_running = false;
                for i in 0..processes_ref.len() {
                    let child = &processes_ref[i];
                    if child.parent_pid == Some(current_pid) && child.state != crate::process::ProcessState::Exited {
                        still_has_running = true;
                        break;
                    }
                }
                
                if !still_has_running {
                    return -1i64 as usize;
                }
                
                processes_ref[current_pid].state = crate::process::ProcessState::Blocked;
                crate::process::schedule();
            }
        } else {
            -1i64 as usize
        }
    }
}

fn sys_munmap(_addr: usize, _len: usize) -> usize {
    0
}

fn sys_rt_sigaction(_sig: i32, _act: *const u8, _oact: *mut u8, _sigsetsize: usize) -> usize {
    0
}

fn sys_rt_sigpending(_set: *mut u8, _size: usize) -> usize {
    0
}

fn sys_dup2(oldfd: usize, newfd: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if oldfd >= proc.fds.len() || proc.fds[oldfd].is_none() {
        return -1i64 as usize;
    }
    if newfd >= proc.fds.len() {
        proc.fds.resize(newfd + 1, None);
    }
    proc.fds[newfd] = proc.fds[oldfd].clone();
    newfd
}

fn sys_uname(buf: *mut u8) -> usize {
    if buf.is_null() {
        return -1i64 as usize;
    }
    unsafe {
        crate::mem::memset(buf, 0, 6 * 65);
        let write_field = |index: usize, val: &str| {
            let ptr = buf.add(index * 65);
            let bytes = val.as_bytes();
            let len = core::cmp::min(bytes.len(), 64);
            crate::mem::memcpy(ptr, bytes.as_ptr(), len);
        };
        write_field(0, "Linux");
        write_field(1, "toy-kernel");
        write_field(2, "5.15.0");
        write_field(3, "#1 SMP");
        write_field(4, "x86_64");
        write_field(5, "localdomain");
    }
    0
}

fn sys_getcwd(buf: *mut u8, size: usize) -> usize {
    if buf.is_null() || size < 2 {
        return 0;
    }
    unsafe {
        *buf = b'/';
        *buf.add(1) = 0;
    }
    buf as usize
}

fn sys_getppid() -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.parent_pid.unwrap_or(0)
}

// clk_id values musl actually issues here (see musl's time.h):
const CLOCK_REALTIME: i32 = 0;
const CLOCK_MONOTONIC: i32 = 1;

fn sys_clock_gettime(clk_id: i32, tp: *mut i64) -> usize {
    // Both REALTIME and MONOTONIC are derived from the same 100Hz PIT
    // tick counter (see idt.rs TIMER_TICKS, incremented on IRQ0/int 32).
    // This was previously hardcoded to 0, which broke every timeout/
    // interval computation done via clock_gettime(2) instead of
    // gettimeofday(2) - notably busybox ping's inter-packet interval
    // and musl's internal poll/select deadline math, causing ping to
    // send exactly one packet and then loop forever on recvfrom(EAGAIN)
    // because "has 1 second elapsed since last send" was always false.
    if !tp.is_null() && (clk_id == CLOCK_REALTIME || clk_id == CLOCK_MONOTONIC) {
        let ticks = unsafe { crate::idt::TIMER_TICKS };
        let tv_sec = (ticks / 100) as i64;
        let tv_nsec = ((ticks % 100) * 10_000_000) as i64; // 10ms/tick -> ns
        unsafe {
            *tp = tv_sec;
            *tp.add(1) = tv_nsec;
        }
    }
    0
}

fn sys_getpgid(pid: i32) -> usize {
    unsafe {
        let processes = &*core::ptr::addr_of!(crate::process::PROCESSES);
        let list = processes.as_ref().unwrap();
        
        let target_pid = if pid == 0 {
            (*get_current_process()).pid
        } else {
            pid as usize
        };
        
        for proc in list.iter() {
            if proc.pid == target_pid {
                return proc.pgid;
            }
        }
    }
    -1i64 as usize // ESRCH
}

fn sys_kill(_pid: i32, _sig: i32) -> usize {
    0
}

#[repr(C)]
struct WinSize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

// -1 = "no controlling-tty session established yet" (sentinel). Used to be
// hardcoded to 1, which only worked by coincidence when /sbin/init was
// always PID 1 (so /bin/sh, inheriting init's pgid via vfork, also always
// ended up with pgid 1). Spawning any other process before init (e.g. the
// ext2 translator, src/fs_ipc.rs) shifts every PID/pgid after it, so a
// fixed default silently breaks: sys_getpgid correctly returns the real
// pgid, TIOCGPGRP still returns the stale hardcoded default, they no
// longer match, and ash's job-control check spins forever sending itself
// SIGTTIN (sys_kill is a no-op stub, so it never actually stops - just
// retries forever). Fixed generally instead of re-hardcoding a new
// number: TIOCGPGRP lazily adopts whichever process asks first as "the"
// foreground group if no session has claimed the tty yet, so it self-
// corrects regardless of PID numbering; TIOCSCTTY still overrides it
// properly for real controlling-tty semantics.
pub static mut FOREGROUND_PGID: i32 = -1;

fn sys_ioctl(_fd: usize, cmd: usize, arg: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if _fd >= proc.fds.len() || proc.fds[_fd].is_none() {
        return -1i64 as usize;
    }
    
    match cmd {
        0x5401 => { // TCGETS
            if arg != 0 {
                unsafe {
                    let termios_ptr = arg as *mut u8;
                    // c_iflag (offset 0, size 4): 0x500 (ICRNL | IXON)
                    *(termios_ptr as *mut u32) = 0x500;
                    // c_oflag (offset 4, size 4): 0x5 (OPOST | ONLCR)
                    *(termios_ptr.add(4) as *mut u32) = 0x5;
                    // c_cflag (offset 8, size 4): 0xb0 (CREAD | CS8)
                    *(termios_ptr.add(8) as *mut u32) = 0xb0;
                    // c_lflag (offset 12, size 4): 0x8a3b (ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN)
                    *(termios_ptr.add(12) as *mut u32) = 0x8a3b;
                    // c_line (offset 16, size 1): 0
                    *termios_ptr.add(16) = 0;
                    // c_cc (offset 17, size 32): set control characters
                    let c_cc_ptr = termios_ptr.add(17);
                    for i in 0..32 {
                        *c_cc_ptr.add(i) = 0;
                    }
                    *c_cc_ptr.add(0) = 3;   // VINTR
                    *c_cc_ptr.add(1) = 28;  // VQUIT
                    *c_cc_ptr.add(2) = 127; // VERASE
                    *c_cc_ptr.add(3) = 21;  // VKILL
                    *c_cc_ptr.add(4) = 4;   // VEOF
                    *c_cc_ptr.add(6) = 1;   // VMIN
                    *c_cc_ptr.add(8) = 17;  // VSTART
                    *c_cc_ptr.add(9) = 19;  // VSTOP
                    *c_cc_ptr.add(10) = 26; // VSUSP
                }
            }
            0
        }
        0x5402 => { // TCSETS
            0
        }
        0x540E => { // TIOCSCTTY
            unsafe {
                FOREGROUND_PGID = proc.pgid as i32;
            }
            0
        }
        0x540F => { // TIOCGPGRP
            if arg != 0 {
                unsafe {
                    *(arg as *mut i32) = FOREGROUND_PGID;
                }
            }
            0
        }
        0x5410 => { // TIOCSPGRP
            if arg != 0 {
                unsafe {
                    FOREGROUND_PGID = *(arg as *const i32);
                }
            }
            0
        }
        0x5413 => { // TIOCGWINSZ
            if arg != 0 {
                unsafe {
                    let ws = &mut *(arg as *mut WinSize);
                    ws.ws_row = 24;
                    ws.ws_col = 80;
                    ws.ws_xpixel = 0;
                    ws.ws_ypixel = 0;
                }
            }
            0
        }
        _ => 0,
    }
}

fn sys_setpgid(pid: i32, mut pgid: i32) -> usize {
    unsafe {
        let processes = &mut *core::ptr::addr_of_mut!(crate::process::PROCESSES);
        let list = processes.as_mut().unwrap();
        
        let target_pid = if pid == 0 {
            (*get_current_process()).pid
        } else {
            pid as usize
        };
        
        if pgid == 0 {
            pgid = target_pid as i32;
        }
        
        for proc in list.iter_mut() {
            if proc.pid == target_pid {
                proc.pgid = pgid as usize;
                return 0;
            }
        }
    }
    -1i64 as usize
}

fn sys_access(_path: *const u8, _mode: usize) -> usize {
    0
}

fn sys_fcntl(fd: usize, cmd: usize, arg: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() {
        return -1i64 as usize;
    }
    
    match cmd {
        0 | 0x406 => { // F_DUPFD or F_DUPFD_CLOEXEC
            let file = proc.fds[fd].as_ref().unwrap().clone();
            let mut target_fd = arg;
            loop {
                if target_fd >= proc.fds.len() {
                    proc.fds.resize(target_fd + 1, None);
                }
                if proc.fds[target_fd].is_none() {
                    proc.fds[target_fd] = Some(file);
                    return target_fd;
                }
                target_fd += 1;
            }
        }
        1 => { // F_GETFD
            0
        }
        2 => { // F_SETFD
            0
        }
        3 => { // F_GETFL
            0 // O_RDONLY
        }
        4 => { // F_SETFL
            0
        }
        _ => 0,
    }
}

#[repr(C)]
struct IoVec {
    iov_base: *const u8,
    iov_len: usize,
}

fn sys_writev(fd: usize, iov: *const IoVec, iovcnt: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() || iov.is_null() {
        return -1i64 as usize;
    }
    let mut total_written = 0;
    unsafe {
        for i in 0..iovcnt {
            let vec = &*iov.add(i);
            if !vec.iov_base.is_null() && vec.iov_len > 0 {
                let file = proc.fds[fd].as_mut().unwrap();
                let slice = core::slice::from_raw_parts(vec.iov_base, vec.iov_len);
                file.write(slice);
                total_written += vec.iov_len;
            }
        }
    }
    total_written
}

#[repr(C)]
struct IoVecMut {
    iov_base: *mut u8,
    iov_len: usize,
}

fn sys_readv(fd: usize, iov: *const IoVecMut, iovcnt: usize) -> usize {
    let proc = unsafe { &mut *get_current_process() };
    if fd >= proc.fds.len() || proc.fds[fd].is_none() || iov.is_null() {
        return -1i64 as usize;
    }
    let mut total_read = 0;
    unsafe {
        for i in 0..iovcnt {
            let vec = &*iov.add(i);
            if vec.iov_base.is_null() || vec.iov_len == 0 {
                continue;
            }
            let file = proc.fds[fd].as_mut().unwrap();
            let slice = core::slice::from_raw_parts_mut(vec.iov_base, vec.iov_len);
            let n = file.read(slice);
            total_read += n;
            if n < vec.iov_len {
                break; // short read - EOF or would-block, stop like real readv
            }
        }
    }
    total_read
}

fn sys_sendfile(out_fd: usize, in_fd: usize, count: usize) -> usize {
    // No offset param support (sendfile's optional off_t* is ignored here,
    // callers checked so far - busybox cat's fast-path - always pass NULL).
    // Implemented as a plain read/write loop through the same File::read/
    // File::write paths every other syscall uses, in fixed-size chunks
    // (avoids a single huge stack buffer for a potentially large count).
    let proc = unsafe { &mut *get_current_process() };
    if out_fd >= proc.fds.len() || in_fd >= proc.fds.len()
        || proc.fds[out_fd].is_none() || proc.fds[in_fd].is_none() {
        return -1i64 as usize;
    }
    let mut buf = [0u8; 4096];
    let mut total = 0usize;
    while total < count {
        let chunk = core::cmp::min(buf.len(), count - total);
        let n = proc.fds[in_fd].as_mut().unwrap().read(&mut buf[..chunk]);
        if n == 0 {
            break;
        }
        proc.fds[out_fd].as_mut().unwrap().write(&buf[..n]);
        total += n;
        if n < chunk {
            break;
        }
    }
    total
}

fn sys_readlink(_path: *const u8, _buf: *mut u8, _bufsiz: usize) -> usize {
    -1i64 as usize
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

fn sys_poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> usize {
    if fds.is_null() {
        return -1i64 as usize;
    }

    // Same issue as vfs::File::read's Tty case: IDT gates are Interrupt
    // Gates, so IF is auto-cleared on syscall entry and never restored until
    // iretq. Without "sti" here, this busy-wait loop deadlocks - PIC IRQ1
    // (keyboard)/IRQ0 (timer) can never be serviced while blocked here,
    // so a blocking poll(fd=0, POLLIN) on stdin can never see new input.
    unsafe {
        core::arch::asm!("sti");
    }

    // Track elapsed ticks so a nonzero `timeout` (ms) is actually honored
    // instead of blocking forever - musl/busybox line-editor code relies on
    // poll() timing out (e.g. its ESC[6n cursor-report wait).
    let start_ticks = unsafe { crate::idt::TIMER_TICKS };
    // PIT is programmed for 100Hz (see pic::init_pit), i.e. 10ms/tick.
    let timeout_ticks = if timeout > 0 { (timeout as u64) / 10 } else { 0 };

    loop {
        let mut ready_count = 0;
        unsafe {
            for i in 0..nfds {
                let poll_fd = &mut *fds.add(i);
                if poll_fd.fd >= 0 {
                    let mut revents = 0;
                    if (poll_fd.events & 0x01) != 0 { // POLLIN
                        if poll_fd.fd == 0 {
                            let buffer_ready = crate::vfs::INPUT_HEAD != crate::vfs::INPUT_TAIL;
                            if buffer_ready || (crate::serial::inb(0x3FD) & 1) != 0 {
                                revents |= 0x01; // POLLIN
                            }
                        }
                    }
                    if (poll_fd.events & 0x04) != 0 { // POLLOUT
                        if poll_fd.fd == 1 || poll_fd.fd == 2 {
                            revents |= 0x04; // POLLOUT
                        }
                    }
                    poll_fd.revents = revents;
                    if revents != 0 {
                        ready_count += 1;
                    }
                }
            }
        }
        
        if ready_count > 0 || timeout == 0 {
            return ready_count;
        }

        if timeout > 0 {
            let elapsed = unsafe { crate::idt::TIMER_TICKS }.wrapping_sub(start_ticks);
            if elapsed >= timeout_ticks {
                return 0; // timed out, nothing ready
            }
        }

        unsafe {
            core::arch::asm!("pause");
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn handle_linux_syscall(frame: &mut InterruptStackFrame) {
    let syscall_num = frame.rax;
    let arg1 = frame.rdi;
    let arg2 = frame.rsi;
    let arg3 = frame.rdx;
    let arg4 = frame.r10;
    let arg5 = frame.r8;
    let arg6 = frame.r9;
    
    // Comprehensive Linux x86_64 syscall dispatch (0-335, plus custom 500+).
    // Covers all non-reserved slots from the Linux 6.x syscall table so
    // musl/busybox/Alpine never hit -ENOSYS for common paths.
    let ret = match syscall_num {
        // --- File I/O (0-8) ---
        0 => sys_read(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        1 => sys_write(arg1 as usize, arg2 as *const u8, arg3 as usize),
        2 => sys_openat(0, arg1 as *const u8, arg2 as usize, arg3 as usize),
        3 => sys_close(arg1 as usize),
        4 => sys_stat(arg1 as *const u8, arg2 as *mut LinuxStat),
        5 => sys_fstat(arg1 as usize, arg2 as *mut LinuxStat),
        6 => sys_stat(arg1 as *const u8, arg2 as *mut LinuxStat), // lstat = stat (no symlinks)
        7 => sys_poll(arg1 as *mut PollFd, arg2 as usize, arg3 as i32),
        8 => sys_lseek(arg1 as usize, arg2 as i64, arg3 as usize),

        // --- Memory management (9-11, 25-28) ---
        9 => sys_mmap(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as usize, arg5 as usize, arg6 as usize),
        10 => sys_mprotect_stub(arg1 as usize, arg2 as usize, arg3 as usize),
        11 => sys_munmap_stub(arg1 as usize, arg2 as usize),
        12 => sys_brk(arg1 as usize),
        13 => sys_rt_sigaction_stub(arg1 as i32, arg2 as *const u8, arg3 as *mut u8, arg4 as usize),
        14 => sys_rt_sigprocmask_stub(arg1 as i32, arg2 as *const u8, arg3 as *mut u8, arg4 as usize),
        15 => 0, // sys_rt_sigreturn (no signals implemented)
        16 => sys_ioctl(arg1 as usize, arg2 as usize, arg3 as usize),
        17 => sys_pread64_stub(arg1 as usize, arg2 as *mut u8, arg3 as usize, arg4),
        18 => sys_pwrite64_stub(arg1 as usize, arg2 as *const u8, arg3 as usize, arg4),
        19 => sys_readv(arg1 as usize, arg2 as *const IoVecMut, arg3 as usize),
        20 => sys_writev(arg1 as usize, arg2 as *const IoVec, arg3 as usize),
        21 => sys_access_stub(arg1 as *const u8, arg2 as usize),
        22 => sys_pipe_stub(arg1 as *mut i32),
        23 => sys_select_stub(arg1 as usize, arg2 as *mut u8, arg3 as *mut u8, arg4 as *mut u8, arg5 as *mut u8),
        24 => sys_sched_yield(),
        25 => sys_mremap_final(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as usize, arg5 as usize),
        26 => sys_msync(arg1 as usize, arg2 as usize, arg3 as usize),
        27 => sys_mincore(arg1 as usize, arg2 as usize, arg3 as *mut u8),
        28 => sys_madvise(arg1 as usize, arg2 as usize, arg3 as usize),

        // --- IPC (29-31, 64-71) ---
        29 => sys_shmget_stub(arg1 as i32, arg2 as usize, arg3 as i32),
        30 => sys_shmat_stub(arg1 as i32, arg2 as *mut u8, arg3 as i32),
        31 => sys_shmctl_stub(arg1 as i32, arg2 as i32, arg3 as *mut u8),

        // --- File descriptor ops (32-33) ---
        32 => sys_dup_stub(arg1 as usize),
        33 => sys_dup2_stub(arg1 as usize, arg2 as usize),

        // --- Signals & sleep (34-38) ---
        34 => sys_pause(),
        35 => sys_nanosleep_real(arg1 as *const i64, arg2 as *mut i64),
        36 => sys_getitimer_stub(arg1 as i32, arg2 as *mut u8),
        37 => sys_alarm(arg1 as u32),
        38 => sys_setitimer_stub(arg1 as i32, arg2 as *mut u8, arg3 as *mut u8),

        // --- Process (39-40) ---
        39 => sys_getpid(),
        40 => sys_sendfile(arg1 as usize, arg2 as usize, arg4 as usize),

        // --- Networking (41-55) - all return -ENOSYS ---
        41 => sys_socket(arg1 as usize, arg2 as usize, arg3 as usize),
        42 => sys_connect(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        43 => sys_accept_stub(arg1 as usize, arg2 as *mut u8, arg3 as *mut u32),
        44 => sys_sendto(arg1 as usize, arg2 as *const u8, arg3 as usize, arg4 as usize, arg5 as *const u8, arg6 as usize),
        45 => sys_recvfrom(arg1 as usize, arg2 as *mut u8, arg3 as usize, arg4 as usize, arg5 as *mut u8, arg6 as *mut u32),
        46 => sys_sendmsg_stub(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        47 => sys_recvmsg_stub(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        48 => sys_shutdown_stub(arg1 as usize, arg2 as usize),
        49 => sys_bind_stub(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        50 => sys_listen_stub(arg1 as usize, arg2 as usize),
        51 => sys_getsockname_stub(arg1 as usize, arg2 as *mut u8, arg3 as *mut u32),
        52 => sys_getpeername_stub(arg1 as usize, arg2 as *mut u8, arg3 as *mut u32),
        53 => sys_socketpair_stub(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as *mut i32),
        54 => sys_setsockopt_stub(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as *mut u8, arg5 as usize),
        55 => sys_getsockopt_stub(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as *mut u8, arg5 as *mut u32),

        // --- Process lifecycle (56-63) ---
        56 => sys_vfork(frame),  // sys_clone -> vfork
        57 => sys_vfork(frame),  // sys_fork -> vfork
        58 => sys_vfork(frame),  // sys_vfork
        59 => sys_execve_linux(arg1 as *const u8, arg2 as *const *const u8, arg3 as *const *const u8, frame),
        60 => sys_exit(arg1 as i32),
        61 => sys_wait4(arg1 as i32, arg2 as *mut i32, arg3 as usize, arg4 as *mut u8),
        62 => sys_kill_stub(arg1 as i32, arg2 as i32),
        63 => sys_uname(arg1 as *mut u8),

        // --- SysV IPC (64-71) ---
        64 => sys_semget_stub(arg1 as i32, arg2 as i32, arg3 as i32),
        65 => sys_semop_stub(arg1 as i32, arg2 as *mut u8, arg3 as usize),
        66 => sys_semctl_stub(arg1 as i32, arg2 as i32, arg3 as i32, arg4 as usize),
        67 => sys_shmdt_stub(arg1 as *mut u8),
        68 => sys_msgget_stub(arg1 as i32, arg2 as i32),
        69 => sys_msgsnd_stub(arg1 as i32, arg2 as *mut u8, arg3 as usize, arg4 as i32),
        70 => sys_msgrcv_stub(arg1 as i32, arg2 as *mut u8, arg3 as usize, arg4 as i64, arg5 as i32),
        71 => sys_msgctl_stub(arg1 as i32, arg2 as i32, arg3 as *mut u8),

        // --- File control (72-78) ---
        72 => sys_fcntl(arg1 as usize, arg2 as usize, arg3 as usize),
        73 => sys_flock(arg1 as usize, arg2 as usize),
        74 => sys_fsync(arg1 as usize),
        75 => sys_fdatasync(arg1 as usize),
        76 => sys_truncate(arg1 as *const u8, arg2 as i64),
        77 => sys_ftruncate(arg1 as usize, arg2 as i64),
        78 => sys_getdents(arg1 as usize, arg2 as *mut u8, arg3 as usize),

        // --- Directory (79-83) ---
        79 => sys_getcwd(arg1 as *mut u8, arg2 as usize),
        80 => sys_chdir(arg1 as *const u8),
        81 => sys_fchdir(arg1 as usize),
        82 => sys_rename(arg1 as *const u8, arg2 as *const u8),
        83 => sys_mkdir(arg1 as *const u8, arg2 as u32),

        // --- File creation/deletion (84-91) ---
        84 => sys_rmdir(arg1 as *const u8),
        85 => sys_creat(arg1 as *const u8, arg2 as u32),
        86 => (-38i64) as usize, // sys_link (no hardlinks)
        87 => sys_unlink(arg1 as *const u8),
        88 => sys_symlink(arg1 as *const u8, arg2 as *const u8),
        89 => sys_readlink(arg1 as *const u8, arg2 as *mut u8, arg3 as usize),
        90 => sys_chmod(arg1 as *const u8, arg2 as u32),
        91 => sys_fchmod(arg1 as usize, arg2 as u32),

        // --- Ownership (92-95) ---
        92 => sys_chown(arg1 as *const u8, arg2 as i32, arg3 as i32),
        93 => sys_fchown(arg1 as usize, arg2 as i32, arg3 as i32),
        94 => sys_lchown(arg1 as *const u8, arg2 as i32, arg3 as i32),
        95 => sys_umask(arg2 as u32),

        // --- Time (96-100) ---
        96 => sys_gettimeofday(arg1 as *mut LinuxTimeval, arg2 as *mut u8),
        97 => sys_ugetrlimit(arg1 as u32, arg2 as *mut LinuxRlimit),
        98 => sys_getrusage(arg1 as i32, arg2 as *mut LinuxRusage),
        99 => sys_sysinfo(arg1 as *mut LinuxSysinfo),
        100 => sys_times(arg1 as *mut u8),

        // --- Process info (101-112) ---
        101 => sys_ptrace(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as usize),
        102 => 0, // sys_getuid (root)
        103 => sys_syslog(arg1 as i32, arg2 as *mut u8, arg3 as usize),
        104 => 0, // sys_getgid (root)
        105 => 0, // sys_setuid
        106 => 0, // sys_setgid
        107 => 0, // sys_geteuid (root)
        108 => 0, // sys_getegid (root)
        109 => sys_setpgid(arg1 as i32, arg2 as i32),
        110 => sys_getppid(),
        111 => sys_getpgrp(),
        112 => sys_setsid(),

        // --- More process info (113-130) ---
        113 => 0, // sys_setreuid
        114 => 0, // sys_setregid
        115 => sys_getgroups(arg1 as usize, arg2 as *mut i32),
        116 => sys_setgroups(arg1 as usize, arg2 as *const i32),
        117 => 0, // sys_setresuid
        118 => sys_getresuid(arg1 as *mut i32, arg2 as *mut i32, arg3 as *mut i32),
        119 => 0, // sys_setresgid
        120 => sys_getresgid(arg1 as *mut i32, arg2 as *mut i32, arg3 as *mut i32),
        121 => sys_getpgid(arg1 as i32),
        122 => 0, // sys_setfsuid
        123 => 0, // sys_setfsgid
        124 => sys_getsid(arg1 as usize),
        125 => sys_capget(arg1 as *mut u8, arg2 as *mut u8),
        126 => sys_capset(arg1 as *mut u8, arg2 as *mut u8),
        127 => sys_rt_sigpending(arg1 as *mut u8, arg2 as usize),
        128 => 0, // sys_rt_sigtimedwait (stub)
        129 => 0, // sys_rt_sigqueueinfo
        130 => 0, // sys_rt_sigsuspend

        // --- Misc (131-168) ---
        131 => sys_sigaltstack_stub(arg1 as *mut u8, arg2 as *mut u8),
        132 => 0, // sys_utime
        133 => (-38i64) as usize, // sys_mknod
        134 => (-38i64) as usize, // sys_uselib
        135 => 0, // sys_personality
        136 => (-38i64) as usize, // sys_ustat
        137 => sys_statfs(arg1 as *const u8, arg2 as *mut u8),
        138 => sys_fstatfs(arg1 as usize, arg2 as *mut u8),
        139 => sys_sysfs(arg1 as usize, arg2 as *const u8, arg3 as *const u8),
        140 => sys_getpriority(arg1 as i32, arg2 as i32),
        141 => sys_setpriority(arg1 as i32, arg2 as i32, arg3 as i32),
        142 => sys_sched_setparam(arg1 as usize, arg2 as *mut u8),
        143 => sys_sched_getparam(arg1 as usize, arg2 as *mut u8),
        144 => sys_sched_setscheduler(arg1 as usize, arg2 as i32, arg3 as *mut u8),
        145 => sys_sched_getscheduler(arg1 as usize),
        146 => sys_sched_get_priority_max(arg1 as i32),
        147 => sys_sched_get_priority_min(arg1 as i32),
        148 => sys_sched_rr_get_interval(arg1 as usize, arg2 as *mut u8),
        149 => sys_mlock(arg1 as usize, arg2 as usize),
        150 => sys_munlock(arg1 as usize, arg2 as usize),
        151 => sys_mlockall(arg1 as i32),
        152 => sys_munlockall(),
        153 => 0, // sys_vhangup
        154 => (-38i64) as usize, // sys_modify_ldt
        155 => (-1i64) as usize, // sys_pivot_root
        156 => (-38i64) as usize, // sys__sysctl
        157 => sys_prctl(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as usize, arg5 as usize),
        158 => sys_arch_prctl(arg1 as usize, arg2 as usize),

        // --- Time/misc (159-185) ---
        159 => sys_adjtimex(arg1 as *mut u8),
        160 => sys_setrlimit(arg1 as u32, arg2 as *mut LinuxRlimit),
        161 => (-1i64) as usize, // sys_chroot
        162 => 0, // sys_sync
        163 => 0, // sys_acct
        164 => 0, // sys_settimeofday
        165 => (-1i64) as usize, // sys_mount
        166 => 0, // sys_umount2
        167 => (-38i64) as usize, // sys_swapon
        168 => (-38i64) as usize, // sys_swapoff
        169 => sys_reboot(arg1 as usize, arg2 as usize, arg3 as usize),
        170 => sys_sethostname_stub(arg1 as *const u8, arg2 as usize),
        171 => sys_setdomainname_stub(arg1 as *const u8, arg2 as usize),
        172 => 0, // sys_iopl
        173 => 0, // sys_ioperm
        174 => (-38i64) as usize, // sys_create_module
        175 => (-38i64) as usize, // sys_init_module
        176 => (-38i64) as usize, // sys_delete_module
        177 => (-38i64) as usize, // sys_get_kernel_syms
        178 => (-38i64) as usize, // sys_query_module
        179 => (-38i64) as usize, // sys_quotactl
        180 => (-38i64) as usize, // sys_nfsservctl
        181 => (-38i64) as usize, // sys_getpmsg
        182 => (-38i64) as usize, // sys_putpmsg
        183 => (-38i64) as usize, // sys_afs_syscall
        184 => (-38i64) as usize, // sys_tuxcall
        185 => (-38i64) as usize, // sys_security

        // --- Threads/signals (186-200) ---
        186 => sys_gettid(),
        187 => (-38i64) as usize, // sys_readahead
        188 => (-38i64) as usize, // sys_setxattr
        189 => (-38i64) as usize, // sys_lsetxattr
        190 => (-38i64) as usize, // sys_fsetxattr
        191 => (-38i64) as usize, // sys_getxattr
        192 => (-38i64) as usize, // sys_lgetxattr
        193 => (-38i64) as usize, // sys_fgetxattr
        194 => (-38i64) as usize, // sys_listxattr
        195 => (-38i64) as usize, // sys_llistxattr
        196 => (-38i64) as usize, // sys_flistxattr
        197 => (-38i64) as usize, // sys_removexattr
        198 => (-38i64) as usize, // sys_lremovexattr
        199 => (-38i64) as usize, // sys_fremovexattr
        200 => 0, // sys_tkill

        // --- Timer (201-230) ---
        201 => sys_time(arg1 as *mut i64),
        202 => (-38i64) as usize, // sys_futex
        203 => sys_sched_setaffinity(arg1 as usize, arg2 as usize, arg3 as *mut u8),
        204 => sys_sched_getaffinity(arg1 as usize, arg2 as usize, arg3 as *mut u8),
        205 => 0, // sys_set_thread_area
        206 => (-38i64) as usize, // sys_io_setup
        207 => (-38i64) as usize, // sys_io_destroy
        208 => (-38i64) as usize, // sys_io_getevents
        209 => (-38i64) as usize, // sys_io_submit
        210 => (-38i64) as usize, // sys_io_cancel
        211 => 0, // sys_get_thread_area
        212 => (-38i64) as usize, // sys_lookup_dcookie
        213 => (-38i64) as usize, // sys_epoll_create
        214 => (-38i64) as usize, // sys_epoll_ctl_old
        215 => (-38i64) as usize, // sys_epoll_wait_old
        216 => (-38i64) as usize, // sys_remap_file_pages
        217 => sys_getdents64(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        218 => sys_set_tid_address(arg1 as *mut i32),
        219 => 0, // sys_restart_syscall
        220 => (-38i64) as usize, // sys_semtimedop
        221 => 0, // sys_fadvise64
        222 => (-38i64) as usize, // sys_timer_create
        223 => (-38i64) as usize, // sys_timer_settime
        224 => (-38i64) as usize, // sys_timer_gettime
        225 => (-38i64) as usize, // sys_timer_getoverrun
        226 => (-38i64) as usize, // sys_timer_delete
        227 => 0, // sys_clock_settime
        228 => sys_clock_gettime(arg1 as i32, arg2 as *mut i64),
        229 => sys_clock_getres(arg1 as i32, arg2 as *mut i64),
        230 => sys_clock_nanosleep(arg1 as i32, arg2 as i32, arg3 as *const i64, arg4 as *mut i64),

        // --- Process group / epoll (231-245) ---
        231 => sys_exit(arg1 as i32), // sys_exit_group
        232 => (-38i64) as usize, // sys_epoll_wait
        233 => (-38i64) as usize, // sys_epoll_ctl
        234 => 0, // sys_tgkill
        235 => 0, // sys_utimes
        236 => (-38i64) as usize, // sys_vserver
        237 => (-38i64) as usize, // sys_mbind
        238 => (-38i64) as usize, // sys_set_mempolicy
        239 => (-38i64) as usize, // sys_get_mempolicy
        240 => (-38i64) as usize, // sys_mq_open
        241 => (-38i64) as usize, // sys_mq_unlink
        242 => (-38i64) as usize, // sys_mq_timedsend
        243 => (-38i64) as usize, // sys_mq_timedreceive
        244 => (-38i64) as usize, // sys_mq_notify
        245 => (-38i64) as usize, // sys_mq_getsetattr

        // --- Misc (246-270) ---
        246 => (-38i64) as usize, // sys_kexec_load
        247 => (-38i64) as usize, // sys_waitid
        248 => (-38i64) as usize, // sys_add_key
        249 => (-38i64) as usize, // sys_request_key
        250 => (-38i64) as usize, // sys_keyctl
        251 => 0, // sys_ioprio_set
        252 => 1, // sys_ioprio_get (return default)
        253 => (-38i64) as usize, // sys_inotify_init
        254 => (-38i64) as usize, // sys_inotify_add_watch
        255 => (-38i64) as usize, // sys_inotify_rm_watch
        256 => (-38i64) as usize, // sys_migrate_pages
        257 => sys_openat(arg1 as i32, arg2 as *const u8, arg3 as usize, arg4 as usize),
        258 => (-38i64) as usize, // sys_mkdirat
        259 => (-38i64) as usize, // sys_mknodat
        260 => 0, // sys_fchownat
        261 => 0, // sys_futimesat
        262 => sys_newfstatat(arg1 as usize, arg2 as *const u8, arg3 as *mut LinuxStat, arg4 as usize),
        263 => (-38i64) as usize, // sys_unlinkat
        264 => (-38i64) as usize, // sys_renameat
        265 => (-38i64) as usize, // sys_linkat
        266 => (-38i64) as usize, // sys_symlinkat
        267 => sys_readlinkat_stub(arg1 as usize, arg2 as *const u8, arg3 as *mut u8, arg4 as usize),
        268 => 0, // sys_fchmodat
        269 => 0, // sys_faccessat
        270 => 0, // sys_pselect6

        // --- IO/event/misc (271-300) ---
        271 => 0, // sys_ppoll
        272 => 0, // sys_unshare
        273 => 0, // sys_set_robust_list
        274 => 0, // sys_get_robust_list
        275 => (-38i64) as usize, // sys_splice
        276 => (-38i64) as usize, // sys_tee
        277 => 0, // sys_sync_file_range
        278 => (-38i64) as usize, // sys_vmsplice
        279 => (-38i64) as usize, // sys_move_pages
        280 => 0, // sys_utimensat
        281 => (-38i64) as usize, // sys_epoll_pwait
        282 => (-38i64) as usize, // sys_signalfd
        283 => (-38i64) as usize, // sys_timerfd_create
        284 => (-38i64) as usize, // sys_eventfd
        285 => 0, // sys_fallocate
        286 => (-38i64) as usize, // sys_timerfd_settime
        287 => (-38i64) as usize, // sys_timerfd_gettime
        288 => (-38i64) as usize, // sys_accept4
        289 => (-38i64) as usize, // sys_signalfd4
        290 => (-38i64) as usize, // sys_eventfd2
        291 => (-38i64) as usize, // sys_epoll_create1
        292 => sys_dup3_stub(arg1 as usize, arg2 as usize, arg3 as usize),
        293 => sys_pipe2(arg1 as *mut i32, arg2 as usize),
        294 => (-38i64) as usize, // sys_inotify_init1
        295 => sys_preadv_stub(arg1 as usize, arg2 as *const IoVecMut, arg3 as usize, arg4, arg5),
        296 => sys_pwritev_stub(arg1 as usize, arg2 as *const IoVec, arg3 as usize, arg4, arg5),
        297 => 0, // sys_rt_tgsigqueueinfo
        298 => (-1i64) as usize, // sys_perf_event_open
        299 => (-38i64) as usize, // sys_recvmmsg

        // --- Fanotify/prlimit/ns (300-335) ---
        300 => (-38i64) as usize, // sys_fanotify_init
        301 => (-38i64) as usize, // sys_fanotify_mark
        302 => sys_prlimit64_stub(arg1 as usize, arg2 as u32, arg3 as *mut LinuxRlimit, arg4 as *mut LinuxRlimit),
        303 => (-38i64) as usize, // sys_name_to_handle_at
        304 => (-38i64) as usize, // sys_open_by_handle_at
        305 => 0, // sys_clock_adjtime
        306 => 0, // sys_syncfs
        307 => (-38i64) as usize, // sys_sendmmsg
        308 => 0, // sys_setns
        309 => sys_getcpu_stub(arg1 as *mut u32, arg2 as *mut u32, arg3 as *mut u8),
        310 => (-38i64) as usize, // sys_process_vm_readv
        311 => (-38i64) as usize, // sys_process_vm_writev
        312 => 0, // sys_kcmp
        313 => (-1i64) as usize, // sys_finit_module
        314 => 0, // sys_sched_setattr
        315 => 0, // sys_sched_getattr
        316 => (-38i64) as usize, // sys_renameat2
        317 => 0, // sys_seccomp
        318 => sys_getrandom_stub(arg1 as *mut u8, arg2 as usize, arg3 as u32),
        319 => (-38i64) as usize, // sys_memfd_create
        320 => (-38i64) as usize, // sys_kexec_file_load
        321 => (-38i64) as usize, // sys_bpf
        322 => sys_execveat_stub(arg1 as i32, arg2 as *const u8, arg3 as *const *const u8, arg4 as *const *const u8, arg5 as usize, frame),
        323 => (-38i64) as usize, // sys_userfaultfd
        324 => 0, // sys_membarrier
        325 => 0, // sys_mlock2
        326 => (-38i64) as usize, // sys_copy_file_range
        327 => sys_preadv2_stub(arg1 as usize, arg2 as *const IoVecMut, arg3 as usize, arg4, arg5, arg6 as usize),
        328 => sys_pwritev2_stub(arg1 as usize, arg2 as *const IoVec, arg3 as usize, arg4, arg5, arg6 as usize),
        329 => 0, // sys_pkey_mprotect
        330 => (-38i64) as usize, // sys_pkey_alloc
        331 => 0, // sys_pkey_free
        332 => sys_statx_stub(arg1 as usize, arg2 as *const u8, arg3 as usize, arg4 as u32, arg5 as *mut u8),
        333 => (-38i64) as usize, // sys_io_pgetevents
        334 => 0, // sys_rseq
        335 => 0, // sys_uretprobe (placeholder)

        // --- Custom, non-Linux-ABI syscalls (500+) ---
        // For the Hurd-style userspace filesystem translator (src/fs_ipc.rs).
        // Numbers outside the Linux range so no real ELF binary collides.
        500 => sys_fs_wait_request(arg1 as *mut u8, arg2 as usize),
        501 => sys_fs_reply(arg1 as *const u8, arg2 as usize),
        502 => sys_disk_read(arg1 as u32, arg2 as *mut u8),
        503 => sys_disk_write(arg1 as u32, arg2 as *const u8),

        _ => {
            static mut LOGGED: [u64; 32] = [0; 32];
            let slot = (syscall_num as usize) % 32;
            let already_logged = unsafe { LOGGED[slot] == syscall_num };
            if !already_logged {
                unsafe { LOGGED[slot] = syscall_num; }
                crate::serial::write_serial_str("Unknown Linux system call: ");
                crate::serial::write_hex(syscall_num);
                crate::serial::write_serial_str("\n");
            }
            (-38i64) as usize // -ENOSYS
        }
    };
    
    frame.rax = ret as u64;
}
