use alloc::vec::Vec;

#[derive(Copy, Clone, PartialEq)]
pub enum ProcessState {
    Ready,
    Running,
    Blocked,
    Exited,
}

pub struct Process {
    pub pid: usize,
    pub rsp: usize, // Current stack pointer
    pub page_table: usize, // PML4 address (0 for kernel threads)
    pub entry_point: usize, // User space entry point
    pub user_rsp: usize, // User space stack pointer
    pub state: ProcessState,
    pub stack_mem: Vec<u8>, // Stack memory owner
    pub fds: Vec<Option<crate::vfs::File>>, // File descriptors
    pub brk_start: usize,
    pub brk_current: usize,
    pub mmap_current: usize,
    pub parent_pid: Option<usize>,
    pub pgid: usize,
}

impl Process {
    pub fn new(pid: usize, entry_point: fn()) -> Self {
        // Allocate a 64KB stack
        let mut stack_mem = alloc::vec![0u8; 65536];
        let stack_top = stack_mem.as_ptr() as usize + stack_mem.len();

        // Align stack to 16 bytes
        let stack_top_aligned = stack_top & !15;

        // Set up initial registers for switch_context
        // In 64-bit, switch_context pops: r15, r14, r13, r12, rbx, rbp, and then ret
        let stack_ptr = (stack_top_aligned - 56) as *mut usize;
        unsafe {
            *stack_ptr.add(0) = 0; // r15
            *stack_ptr.add(1) = 0; // r14
            *stack_ptr.add(2) = 0; // r13
            *stack_ptr.add(3) = 0; // r12
            *stack_ptr.add(4) = 0; // rbx
            *stack_ptr.add(5) = 0; // rbp
            *stack_ptr.add(6) = entry_point as usize; // rip (return address)
        }

        let mut fds = Vec::new();
        fds.push(Some(crate::vfs::File::open_tty())); // stdin (0)
        fds.push(Some(crate::vfs::File::open_tty())); // stdout (1)
        fds.push(Some(crate::vfs::File::open_tty())); // stderr (2)

        Self {
            pid,
            rsp: stack_ptr as usize,
            page_table: 0,
            entry_point: 0,
            user_rsp: 0,
            state: ProcessState::Ready,
            stack_mem,
            fds,
            brk_start: 0,
            brk_current: 0,
            mmap_current: 0x20000000,
            parent_pid: None,
            pgid: pid,
        }
    }
}

unsafe extern "C" {
    fn switch_context(prev_rsp: *mut usize, next_rsp: usize);
}

pub static mut PROCESSES: Option<Vec<Process>> = None;
pub static mut CURRENT_PROCESS_INDEX: usize = 0;

/// Ctrl+C from the keyboard IRQ handler (src/idt.rs). Mirrors sys_exit's
/// bookkeeping (mark Exited, wake parent) but is safe to call from
/// interrupt context: no `schedule()` call here, the next timer tick will
/// naturally skip Exited processes. Terminates every process in the
/// current foreground process group (crate::syscall::FOREGROUND_PGID),
/// matching how a real tty driver delivers SIGINT to the fg pgrp.
pub fn sigint_foreground() {
    unsafe {
        let fg_pgid = crate::syscall::FOREGROUND_PGID;
        if fg_pgid <= 0 {
            return;
        }
        let processes = &mut *core::ptr::addr_of_mut!(PROCESSES);
        let list = match processes.as_mut() {
            Some(l) => l,
            None => return,
        };
        for i in 0..list.len() {
            if list[i].pgid as i32 == fg_pgid && list[i].state != ProcessState::Exited {
                list[i].state = ProcessState::Exited;
                if let Some(parent_pid) = list[i].parent_pid {
                    if parent_pid < list.len() {
                        list[parent_pid].state = ProcessState::Ready;
                    }
                }
            }
        }
    }
}

pub fn init_scheduler() {
    unsafe {
        let mut list = Vec::new();
        let mut fds = Vec::new();
        fds.push(Some(crate::vfs::File::open_tty()));
        fds.push(Some(crate::vfs::File::open_tty()));
        fds.push(Some(crate::vfs::File::open_tty()));

        // Process 0 represents the main kernel context
        list.push(Process {
            pid: 0,
            rsp: 0,
            page_table: 0,
            entry_point: 0,
            user_rsp: 0,
            state: ProcessState::Running,
            stack_mem: Vec::new(),
            fds,
            brk_start: 0,
            brk_current: 0,
            mmap_current: 0x20000000,
            parent_pid: None,
            pgid: 0,
        });
        PROCESSES = Some(list);
        CURRENT_PROCESS_INDEX = 0;
    }
}

pub fn spawn(entry_point: fn()) {
    unsafe {
        let processes = unsafe { &mut *core::ptr::addr_of_mut!(PROCESSES) }.as_mut().unwrap();
        let pid = processes.len();
        processes.push(Process::new(pid, entry_point));
    }
}

pub fn spawn_user(pml4: usize, entry_point: usize, user_rsp: usize) {
    unsafe {
        let processes = unsafe { &mut *core::ptr::addr_of_mut!(PROCESSES) }.as_mut().unwrap();
        let pid = processes.len();
        
        let mut proc = Process::new(pid, user_process_trampoline);
        proc.page_table = pml4;
        proc.entry_point = entry_point;
        proc.user_rsp = user_rsp;
        proc.brk_start = 0x10000000;
        proc.brk_current = 0x10000000;
        
        processes.push(proc);
    }
}

fn user_process_trampoline() {
    let proc = unsafe { &mut *get_current_process() };
    let entry = proc.entry_point;
    let rsp = proc.user_rsp;
    
    // Set up GDT TSS stack pointer for Ring 3 to Ring 0 transitions
    let kstack_top = proc.stack_mem.as_ptr() as usize + proc.stack_mem.len();
    crate::gdt::set_kernel_stack(kstack_top as u64);
    
    unsafe {
        jump_to_user_space(entry, rsp);
    }
}

pub unsafe fn jump_to_user_space(entry_point: usize, user_rsp: usize) -> ! {
    unsafe {
        core::arch::asm!(
            "cli",
            "mov ax, 0x1B",
            "mov ds, ax",
            "mov es, ax",
            "mov fs, ax",
            "mov gs, ax",
            "push 0x1B", // ss (User Data Segment)
            "push rdi",  // rsp (User Stack Pointer)
            "push 0x202", // rflags (Interrupts enabled, IOPL=0)
            "push 0x23",  // cs (User Code Segment)
            "push rdx",  // rip (User entry point)
            "iretq",
            in("rdi") user_rsp,
            in("rdx") entry_point,
            options(noreturn)
        )
    }
}

pub fn schedule() {
    unsafe {
        let processes = unsafe { &mut *core::ptr::addr_of_mut!(PROCESSES) }.as_mut().unwrap();
        if processes.len() <= 1 {
            return; // No other tasks to schedule
        }

        let prev_idx = CURRENT_PROCESS_INDEX;
        let mut next_idx = (prev_idx + 1) % processes.len();
        while next_idx != prev_idx {
            if next_idx != 0 && processes[next_idx].state == ProcessState::Ready {
                break;
            }
            next_idx = (next_idx + 1) % processes.len();
        }

        // If no ready task, check if the current running task is still runnable
        if next_idx == prev_idx {
            if processes[prev_idx].state == ProcessState::Running {
                return; // Keep running the current task
            } else {
                // Halt CPU if nothing is ready
                loop {
                    core::arch::asm!("hlt");
                }
            }
        }

        // Perform context switch
        let prev_proc_ptr = &mut processes[prev_idx] as *mut Process;
        let next_proc_ptr = &mut processes[next_idx] as *mut Process;

        // Note: this runs on every context switch (many times per second
        // once the timer/scheduler is live). write_serial_str also mirrors
        // to the VGA text buffer (src/serial.rs), so a per-switch debug
        // print here spammed the actual visible terminal continuously.
        // Removed - re-add temporarily if debugging the scheduler itself.

        if (*prev_proc_ptr).state == ProcessState::Running {
            (*prev_proc_ptr).state = ProcessState::Ready;
        }
        (*next_proc_ptr).state = ProcessState::Running;
        CURRENT_PROCESS_INDEX = next_idx;

        // Switch address spaces if necessary
        if (*next_proc_ptr).page_table != 0 {
            core::arch::asm!("mov cr3, {}", in(reg) (*next_proc_ptr).page_table);
            
            // Set up GDT TSS stack pointer for Ring 3 to Ring 0 transitions
            let kstack_top = (*next_proc_ptr).stack_mem.as_ptr() as usize + (*next_proc_ptr).stack_mem.len();
            crate::gdt::set_kernel_stack(kstack_top as u64);
        } else {
            // Restore boot page table (which we know starts at physical address p4_table = 0x102000)
            // But since all process page tables inherit all kernel identity mappings, it is completely fine
            // to run kernel tasks in any user process's page table!
        }

        switch_context(&mut (*prev_proc_ptr).rsp, (*next_proc_ptr).rsp);
    }
}

pub fn get_current_process() -> *mut Process {
    unsafe {
        let processes = unsafe { &mut *core::ptr::addr_of_mut!(PROCESSES) }.as_mut().unwrap();
        &mut processes[CURRENT_PROCESS_INDEX] as *mut Process
    }
}
