#[derive(Copy, Clone)]
#[repr(C, packed)]
pub struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_middle: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    pub const fn new() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_middle: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    pub fn set_handler(&mut self, selector: u16, handler: usize, dpl: u8) {
        self.offset_low = (handler & 0xFFFF) as u16;
        self.selector = selector;
        self.ist = 0;
        self.type_attr = 0x80 | (dpl << 5) | 0x0E; // Present, DPL, 64-bit Interrupt Gate (0xE)
        self.offset_middle = ((handler >> 16) & 0xFFFF) as u16;
        self.offset_high = (handler >> 32) as u32;
        self.reserved = 0;
    }
}

#[repr(C, packed)]
struct IdtDescriptor {
    limit: u16,
    base: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct InterruptStackFrame {
    // Pushed by common handler
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub r8:  u64,
    pub r9:  u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    // Pushed by stub
    pub int_num: u64,
    pub error_code: u64,
    // Pushed by CPU
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

static mut IDT: [IdtEntry; 256] = [IdtEntry::new(); 256];

unsafe extern "C" {
    fn interrupt_stub_0();
    fn interrupt_stub_1();
    fn interrupt_stub_2();
    fn interrupt_stub_3();
    fn interrupt_stub_4();
    fn interrupt_stub_5();
    fn interrupt_stub_6();
    fn interrupt_stub_7();
    fn interrupt_stub_8();
    fn interrupt_stub_9();
    fn interrupt_stub_10();
    fn interrupt_stub_11();
    fn interrupt_stub_12();
    fn interrupt_stub_13();
    fn interrupt_stub_14();
    fn interrupt_stub_15();
    fn interrupt_stub_16();
    fn interrupt_stub_17();
    fn interrupt_stub_18();
    fn interrupt_stub_19();
    fn interrupt_stub_20();
    fn interrupt_stub_21();
    fn interrupt_stub_22();
    fn interrupt_stub_23();
    fn interrupt_stub_24();
    fn interrupt_stub_25();
    fn interrupt_stub_26();
    fn interrupt_stub_27();
    fn interrupt_stub_28();
    fn interrupt_stub_29();
    fn interrupt_stub_30();
    fn interrupt_stub_31();
    fn interrupt_stub_32();
    fn interrupt_stub_33();
    fn interrupt_stub_128();
}

pub fn init_idt() {
    unsafe {
        let stubs: [usize; 34] = [
            interrupt_stub_0 as *const () as usize, interrupt_stub_1 as *const () as usize, interrupt_stub_2 as *const () as usize,
            interrupt_stub_3 as *const () as usize, interrupt_stub_4 as *const () as usize, interrupt_stub_5 as *const () as usize,
            interrupt_stub_6 as *const () as usize, interrupt_stub_7 as *const () as usize, interrupt_stub_8 as *const () as usize,
            interrupt_stub_9 as *const () as usize, interrupt_stub_10 as *const () as usize, interrupt_stub_11 as *const () as usize,
            interrupt_stub_12 as *const () as usize, interrupt_stub_13 as *const () as usize, interrupt_stub_14 as *const () as usize,
            interrupt_stub_15 as *const () as usize, interrupt_stub_16 as *const () as usize, interrupt_stub_17 as *const () as usize,
            interrupt_stub_18 as *const () as usize, interrupt_stub_19 as *const () as usize, interrupt_stub_20 as *const () as usize,
            interrupt_stub_21 as *const () as usize, interrupt_stub_22 as *const () as usize, interrupt_stub_23 as *const () as usize,
            interrupt_stub_24 as *const () as usize, interrupt_stub_25 as *const () as usize, interrupt_stub_26 as *const () as usize,
            interrupt_stub_27 as *const () as usize, interrupt_stub_28 as *const () as usize, interrupt_stub_29 as *const () as usize,
            interrupt_stub_30 as *const () as usize, interrupt_stub_31 as *const () as usize, interrupt_stub_32 as *const () as usize,
            interrupt_stub_33 as *const () as usize,
        ];

        // Register exception & IRQ handlers (DPL=0)
        for i in 0..34 {
            IDT[i].set_handler(0x08, stubs[i], 0);
        }

        // Register syscall handler (int 0x80) with DPL=3 so userspace can invoke it!
        IDT[128].set_handler(0x08, interrupt_stub_128 as *const () as usize, 3);

        let idt_ptr = core::ptr::addr_of_mut!(IDT);
        let idtr = IdtDescriptor {
            limit: (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16,
            base: idt_ptr as u64,
        };

        core::arch::asm!("lidt [{}]", in(reg) &idtr, options(readonly, nostack));
    }
}

// Global timer tick counter
pub static mut TIMER_TICKS: u64 = 0;

// The main interrupt router called from assembly
#[unsafe(no_mangle)]
pub extern "C" fn handle_interrupt(frame: *mut InterruptStackFrame) {
    let f = unsafe { &mut *frame };

    if f.int_num < 32 {
        let cr2: u64;
        let cr3: u64;
        unsafe {
            core::arch::asm!("mov {}, cr2", out(reg) cr2);
            core::arch::asm!("mov {}, cr3", out(reg) cr3);
        }

        // Page fault (#PF, vector 14): try to grow the user stack on demand
        // before falling back to the panic path. The ELF loader maps a fixed
        // 8-page (32KB) stack at [0x7FFFE000, 0x80000000); if userspace grows
        // RSP below that (deeper recursion / bigger buffers than expected),
        // map additional pages down to STACK_GROW_LIMIT instead of dying.
        if f.int_num == 14 {
            const STACK_TOP: u64 = 0x8000_0000;
            const STACK_GROW_LIMIT: u64 = 0x7FE0_0000; // cap growth at 2MB total
            let from_user = (f.cs & 3) == 3;
            let pml4_addr = (cr3 & !0xFFF) as usize;
            if from_user
                && cr2 < STACK_TOP
                && cr2 >= STACK_GROW_LIMIT
                && crate::elf::get_page_phys_addr(pml4_addr, cr2 as usize).is_none()
            {
                let vaddr = (cr2 as usize) & !0xFFF;
                if let Some(phys) = crate::memory::allocate_page() {
                    unsafe {
                        crate::elf::zero_phys_page(phys);
                        crate::memory::map_page_in_table(pml4_addr, vaddr, phys, 0x07);
                    }
                    // Page now mapped; return and let the CPU retry the
                    // faulting instruction via iret.
                    return;
                }
            }
        }

        // CPU Exception! Print register dump and panic.
        crate::serial::write_serial_str("\n================ CPU EXCEPTION ================\n");
        crate::serial::write_serial_str("Exception number: ");
        crate::serial::write_hex(f.int_num);
        crate::serial::write_serial_str("\nError Code:       ");
        crate::serial::write_hex(f.error_code);
        crate::serial::write_serial_str("\nCR2 (Fault Addr): ");
        crate::serial::write_hex(cr2);
        crate::serial::write_serial_str("\nCR3 (PML4 Addr):  ");
        crate::serial::write_hex(cr3);
        crate::serial::write_serial_str("\nRIP:              ");
        crate::serial::write_hex(f.rip);
        crate::serial::write_serial_str("\nCS:               ");
        crate::serial::write_hex(f.cs);
        crate::serial::write_serial_str("\nRFLAGS:           ");
        crate::serial::write_hex(f.rflags);
        crate::serial::write_serial_str("\nRSP:              ");
        crate::serial::write_hex(f.rsp);
        crate::serial::write_serial_str("\nSS:               ");
        crate::serial::write_hex(f.ss);
        crate::serial::write_serial_str("\nRAX: ");
        crate::serial::write_hex(f.rax);
        crate::serial::write_serial_str(" RBX: ");
        crate::serial::write_hex(f.rbx);
        crate::serial::write_serial_str("\nRCX: ");
        crate::serial::write_hex(f.rcx);
        crate::serial::write_serial_str(" RDX: ");
        crate::serial::write_hex(f.rdx);
        crate::serial::write_serial_str("\nRSI: ");
        crate::serial::write_hex(f.rsi);
        crate::serial::write_serial_str(" RDI: ");
        crate::serial::write_hex(f.rdi);
        crate::serial::write_serial_str("\nRBP: ");
        crate::serial::write_hex(f.rbp);
        crate::serial::write_serial_str("\nStack trace (RSP):");
        if f.rsp >= 0x1000 && f.rsp < 0x80000000 {
            let pml4_addr = (cr3 & !0xFFF) as usize;
            let rsp_ptr = f.rsp as *const u64;
            for offset in 0..16 {
                let addr = f.rsp + offset * 8;
                // Only dereference pages actually mapped in the faulting
                // process's page tables. Blindly reading here previously
                // caused a *second* #PF (on the same unmapped CR2) while
                // already inside the exception handler, which recursed
                // until the kernel stack was exhausted and escalated to a
                // real CPU #DF/triple fault.
                if addr < 0x80000000
                    && crate::elf::get_page_phys_addr(pml4_addr, addr as usize).is_some()
                {
                    unsafe {
                        let val = *rsp_ptr.add(offset as usize);
                        crate::serial::write_serial_str("\n  [RSP+");
                        crate::serial::write_hex(offset * 8);
                        crate::serial::write_serial_str("]: ");
                        crate::serial::write_hex(val);
                    }
                }
            }
        }
        crate::serial::write_serial_str("\n===============================================\n");
        panic!("CPU Exception");
    } else if f.int_num == 32 {
        // Timer Interrupt
        unsafe {
            TIMER_TICKS += 1;
        }
        // Send End of Interrupt (EOI) to PIC
        unsafe {
            crate::serial::outb(0x20, 0x20);
        }
        // No IRQ line wired for virtio-net yet - piggyback network polling
        // on the 100Hz timer tick instead.
        crate::net::poll();
    } else if f.int_num == 33 {
        // Keyboard Interrupt
        // Read scan code from keyboard controller port 0x60
        let scancode = unsafe { crate::serial::inb(0x60) };

        // 0xE0 introduces an extended scancode (arrows, Home/End/PgUp/PgDn/
        // Insert/Delete, RCtrl, RAlt, keypad-/, etc - see
        // https://homepages.cwi.nl/~aeb/linux/kbd/scancodes-1.html #1.5).
        // Consume the prefix, then decode the *next* interrupt's byte below.
        if scancode == 0xE0 {
            unsafe { EXTENDED_PREFIX = true; }
            unsafe {
                crate::serial::outb(0x20, 0x20);
            }
            return;
        }

        if unsafe { EXTENDED_PREFIX } {
            unsafe { EXTENDED_PREFIX = false; }
            // Only handle make codes (key press); ignore break codes (bit 7 set).
            if scancode < 0x80 {
                // Translate to the ANSI/VT100 sequences the "linux" terminfo
                // entry (TERM=linux, see userspace/init.c) expects: kcuu1/
                // kcud1/kcuf1/kcub1 = \E[A/B/C/D, khome/kend = \E[1~/\E[4~,
                // kdch1 = \E[3~, kpp/knp (PgUp/PgDn) = \E[5~/\E[6~,
                // kich1 (Insert) = \E[2~.
                let seq: &[u8] = match scancode {
                    0x48 => b"\x1b[A",   // Up
                    0x50 => b"\x1b[B",   // Down
                    0x4D => b"\x1b[C",   // Right
                    0x4B => b"\x1b[D",   // Left
                    0x47 => b"\x1b[1~",  // Home
                    0x4F => b"\x1b[4~",  // End
                    0x53 => b"\x1b[3~",  // Delete
                    0x49 => b"\x1b[5~",  // Page Up
                    0x51 => b"\x1b[6~",  // Page Down
                    0x52 => b"\x1b[2~",  // Insert
                    0x1C => b"\n",       // Keypad Enter
                    0x35 => b"/",        // Keypad /
                    _ => b"",
                };
                for &b in seq {
                    crate::vfs::push_input_char(b);
                }
            }
            unsafe {
                crate::serial::outb(0x20, 0x20);
            }
            return;
        }

        // Handle Shift keys
        if scancode == 0x2A || scancode == 0x36 {
            unsafe { SHIFT_STATE = true; }
        } else if scancode == 0xAA || scancode == 0xB6 {
            unsafe { SHIFT_STATE = false; }
        // Left Ctrl (0x1D) - track held state so Ctrl+<key> combos can be
        // detected below instead of just inserting the plain letter.
        } else if scancode == 0x1D {
            unsafe { CTRL_STATE = true; }
        } else if scancode == 0x9D {
            unsafe { CTRL_STATE = false; }
        } else if unsafe { CTRL_STATE } && scancode == 0x2E {
            // Ctrl+C ('c' make code 0x2E): deliver SIGINT to the
            // foreground process group instead of typing 'c'.
            crate::process::sigint_foreground();
        } else if unsafe { CTRL_STATE } && scancode == 0x20 {
            // Ctrl+D ('d' make code 0x20): push raw EOF byte (0x04) so
            // ash's read() sees end-of-input, same as a real tty's VEOF.
            crate::vfs::push_input_char(0x04);
        } else if scancode < 128 {
            let shift = unsafe { SHIFT_STATE };
            let c = if shift {
                SCANCODE_MAP_SHIFT[scancode as usize]
            } else {
                SCANCODE_MAP[scancode as usize]
            };
            if c != '\0' {
                crate::vfs::push_input_char(c as u8);
            }
        }
        
        // Send EOI to PIC
        unsafe {
            crate::serial::outb(0x20, 0x20);
        }
    } else if f.int_num == 128 {
        // Syscall 0x80 handler
        // Pass to syscall dispatcher
        crate::syscall::handle_syscall_int80(f);
    } else {
        // Unknown interrupt
        crate::serial::write_serial_str("Unknown Interrupt: ");
        crate::serial::write_hex(f.int_num);
        crate::serial::write_serial_str("\n");
        // Send EOI to master and slave PIC
        unsafe {
            crate::serial::outb(0x20, 0x20);
            crate::serial::outb(0xA0, 0x20);
        }
    }
}

pub static mut SHIFT_STATE: bool = false;
static mut EXTENDED_PREFIX: bool = false;
static mut CTRL_STATE: bool = false;

// Backspace key sends DEL (0x7F), not BS (0x08): matches VERASE=127 in the
// fake termios TCGETS reports (src/syscall.rs) and TERM=linux convention
// (userspace/init.c) - Linux console traditionally maps backspace to ^?.
const SCANCODE_MAP: [char; 128] = [
    '\0', '\x1b', '1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '-', '=', '\x7f',
    '\t', 'q', 'w', 'e', 'r', 't', 'y', 'u', 'i', 'o', 'p', '[', ']', '\n',
    '\0', 'a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l', ';', '\'', '`',
    '\0', '\\', 'z', 'x', 'c', 'v', 'b', 'n', 'm', ',', '.', '/', '\0',
    '*', '\0', ' ', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '-', '\0', '\0', '\0',
    '\0', '+', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0'
];

const SCANCODE_MAP_SHIFT: [char; 128] = [
    '\0', '\x1b', '!', '@', '#', '$', '%', '^', '&', '*', '(', ')', '_', '+', '\x7f',
    '\t', 'Q', 'W', 'E', 'R', 'T', 'Y', 'U', 'I', 'O', 'P', '{', '}', '\n',
    '\0', 'A', 'S', 'D', 'F', 'G', 'H', 'J', 'K', 'L', ':', '"', '~',
    '\0', '|', 'Z', 'X', 'C', 'V', 'B', 'N', 'M', '<', '>', '?', '\0',
    '*', '\0', ' ', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '-', '\0', '\0', '\0',
    '\0', '+', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0',
    '\0', '\0', '\0', '\0', '\0', '\0', '\0', '\0'
];
