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

// openat(dirfd, path, flags, mode): musl's opendir()/open() call this
// (syscall 257), not legacy open (2), on any semi-modern glibc/musl. It
// was completely unhandled (fell to default -ENOSYS), so opendir() always
// failed - that's why `ls` printed a single fallback "." instead of a
// real directory listing (see sys_getdents64, never even got called).
// `dirfd` is ignored: sys_chdir is a no-op and getcwd always returns "/",
// so every path is already resolved as absolute/root-relative - there is
// no real "relative to some other open dir fd" case to support yet.
fn sys_openat(_dirfd: i32, path_ptr: *const u8, _flags: usize, _mode: usize) -> usize {
    sys_open(path_ptr)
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
        } else {
            (*statbuf).st_mode = 0o100644;
            (*statbuf).st_size = 1024;
        }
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

fn sys_set_tid_address(tidptr: *mut i32) -> usize {
    let proc = unsafe { &*get_current_process() };
    proc.pid
}

fn sys_chdir(path_ptr: *const u8) -> usize {
    0
}

fn sys_mmap(addr: usize, len: usize, _prot: usize, flags: usize, fd: usize, offset: usize) -> usize {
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
            processes[idx].parent_pid = None;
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
                    processes_ref[idx].parent_pid = None;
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

fn sys_clock_gettime(_clk_id: i32, tp: *mut i64) -> usize {
    if !tp.is_null() {
        unsafe {
            *tp = 0;
            *tp.add(1) = 0;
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

pub static mut FOREGROUND_PGID: i32 = 1;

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
    
    let ret = match syscall_num {
        0 => sys_read(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        1 => sys_write(arg1 as usize, arg2 as *const u8, arg3 as usize),
        2 => sys_open(arg1 as *const u8),
        3 => sys_close(arg1 as usize),
        4 => sys_stat(arg1 as *const u8, arg2 as *mut LinuxStat),
        5 => sys_fstat(arg1 as usize, arg2 as *mut LinuxStat),
        // sys_lstat: our VFS has no symlinks, so identical to sys_stat.
        // Was unhandled entirely (fell to default -ENOSYS), which broke
        // busybox `ls`'s per-entry color lookup - it silently gave up and
        // printed a single garbled "." instead of a real listing.
        6 => sys_stat(arg1 as *const u8, arg2 as *mut LinuxStat),
        7 => sys_poll(arg1 as *mut PollFd, arg2 as usize, arg3 as i32),
        9 => sys_mmap(arg1 as usize, arg2 as usize, arg3 as usize, arg4 as usize, arg5 as usize, arg6 as usize),
        10 => sys_mprotect(arg1 as usize, arg2 as usize, arg3 as usize),
        11 => sys_munmap(arg1 as usize, arg2 as usize),
        13 => sys_rt_sigaction(arg1 as i32, arg2 as *const u8, arg3 as *mut u8, arg4 as usize),
        20 => sys_writev(arg1 as usize, arg2 as *const IoVec, arg3 as usize),
        21 => sys_access(arg1 as *const u8, arg2 as usize),
        33 => sys_dup2(arg1 as usize, arg2 as usize),
        35 => sys_nanosleep(arg1 as *const u8, arg2 as *mut u8),
        41 => -1i64 as usize, // sys_socket
        44 => -1i64 as usize, // sys_sendto
        56 => sys_vfork(frame), // sys_clone (redirect to vfork)
        57 => sys_vfork(frame), // sys_fork (redirect to vfork)
        58 => sys_vfork(frame), // sys_vfork
        61 => sys_wait4(arg1 as i32, arg2 as *mut i32, arg3 as usize, arg4 as *mut u8),
        62 => sys_kill(arg1 as i32, arg2 as i32),
        63 => sys_uname(arg1 as *mut u8),
        72 => sys_fcntl(arg1 as usize, arg2 as usize, arg3 as usize),
        79 => sys_getcwd(arg1 as *mut u8, arg2 as usize),
        80 => sys_chdir(arg1 as *const u8),
        107 => sys_readlink(arg1 as *const u8, arg2 as *mut u8, arg3 as usize),
        109 => sys_setpgid(arg1 as i32, arg2 as i32),
        110 => sys_getppid(),
        112 => sys_setsid(),
        121 => sys_getpgid(arg1 as i32),
        128 => sys_rt_sigpending(arg1 as *mut u8, arg2 as usize),
        12 => sys_brk(arg1 as usize),
        14 => 0, // sys_rt_sigprocmask stub
        16 => sys_ioctl(arg1 as usize, arg2 as usize, arg3 as usize),
        39 => sys_getpid(),
        59 => sys_execve_linux(arg1 as *const u8, arg2 as *const *const u8, arg3 as *const *const u8, frame),
        60 => sys_exit(arg1 as i32),
        102 => 0, // sys_getuid (0 = root)
        104 => 0, // sys_getgid (0 = root)
        105 => 0, // sys_geteuid (0 = root)
        106 => 0, // sys_getegid (0 = root)
        158 => sys_arch_prctl(arg1 as usize, arg2 as usize),
        169 => sys_reboot(arg1 as usize, arg2 as usize, arg3 as usize),
        217 => sys_getdents64(arg1 as usize, arg2 as *mut u8, arg3 as usize),
        218 => sys_set_tid_address(arg1 as *mut i32),
        228 => sys_clock_gettime(arg1 as i32, arg2 as *mut i64),
        231 => sys_exit(arg1 as i32), // sys_exit_group
        262 => sys_newfstatat(arg1 as usize, arg2 as *const u8, arg3 as *mut LinuxStat, arg4 as usize),
        99 => sys_sysinfo(arg1 as *mut LinuxSysinfo),
        257 => sys_openat(arg1 as i32, arg2 as *const u8, arg3 as usize, arg4 as usize),
        // sys_mremap: not implemented. Return -ENOSYS (proper -errno
        // convention, not a bare -1) so musl/busybox's realloc() sees a
        // real error and gives up immediately instead of retrying the
        // resize in a loop (that retry loop is what was flooding the
        // serial log with hundreds of "Unknown Linux system call: 0x19"
        // lines before eventually failing with "out of memory" anyway).
        25 => (-38i64) as usize, // -ENOSYS
        _ => {
            // Unknown syscall: fail with -ENOSYS (correct -errno convention)
            // instead of a bare -1i64, and log it once per *type* rather
            // than once per call so a retry loop from an unimplemented
            // syscall can't flood the serial log.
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
