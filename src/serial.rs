use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn set_verbose(v: bool) {
    VERBOSE.store(v, Ordering::Relaxed);
}

pub fn is_verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

pub unsafe fn outb(port: u16, val: u8) {
    unsafe {
        core::arch::asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
    }
}

pub unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    unsafe {
        core::arch::asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

pub unsafe fn outw(port: u16, val: u16) {
    unsafe {
        core::arch::asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
    }
}

pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    unsafe {
        core::arch::asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

pub unsafe fn outl(port: u16, val: u32) {
    unsafe {
        core::arch::asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
    }
}

pub unsafe fn inl(port: u16) -> u32 {
    let val: u32;
    unsafe {
        core::arch::asm!("in eax, dx", out("eax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

const PORT_COM1: u16 = 0x3F8;

pub fn init_serial() {
    unsafe {
        outb(PORT_COM1 + 1, 0x00); // Disable all interrupts
        outb(PORT_COM1 + 3, 0x80); // Enable DLAB (set baud rate divisor)
        outb(PORT_COM1 + 0, 0x03); // Set divisor to 3 (lo byte) 38400 baud
        outb(PORT_COM1 + 1, 0x00); //                  (hi byte)
        outb(PORT_COM1 + 3, 0x03); // 8 bits, no parity, one stop bit
        outb(PORT_COM1 + 2, 0xC7); // Enable FIFO, clear them, with 14-byte threshold
        outb(PORT_COM1 + 4, 0x0B); // IRQs enabled, RTS/DSR set
    }
}

fn is_transmit_empty() -> bool {
    unsafe { (inb(PORT_COM1 + 5) & 0x20) != 0 }
}

static mut VGA_CURSOR: usize = 0;

// Minimal ANSI/VT100 escape-sequence parser state. Without this, ESC
// (0x1B) bytes were silently dropped by write_vga_byte but the printable
// bytes that follow (e.g. '[', 'J', '6', 'n' from ash's "\x1b[J" erase or
// "\x1b[6n" cursor-position query) fell through to the normal-character
// path and got rendered as literal garbage text on screen.
const ANSI_NORMAL: u8 = 0;
const ANSI_ESC: u8 = 1;
const ANSI_CSI: u8 = 2;
static mut ANSI_STATE: u8 = ANSI_NORMAL;
static mut CSI_PARAMS: [u16; 4] = [0; 4];
static mut CSI_PARAM_COUNT: usize = 0;
static mut CSI_CUR_PARAM: u16 = 0;
static mut CSI_HAS_DIGITS: bool = false;

fn csi_param(idx: usize, default: u16) -> u16 {
    unsafe {
        if idx < CSI_PARAM_COUNT && CSI_PARAMS[idx] != 0 {
            CSI_PARAMS[idx]
        } else {
            default
        }
    }
}

// Executes a completed CSI sequence's final byte (e.g. 'J', 'K', 'H', 'A'..'D').
// Swallows anything unrecognized (e.g. 'm' SGR color, 'n' device status
// report - already answered elsewhere, see vfs.rs fix #12) instead of
// letting it leak onto the screen as text.
unsafe fn csi_dispatch(vga_buffer: *mut u16, color: u16, final_byte: u8) {
    unsafe {
        let row = VGA_CURSOR / 80;
        let col = VGA_CURSOR % 80;
        match final_byte {
            b'J' => { // Erase in Display
                let n = csi_param(0, 0);
                let (start, end) = match n {
                    1 => (0usize, VGA_CURSOR + 1),
                    2 | 3 => (0usize, 80 * 25),
                    _ => (VGA_CURSOR, 80 * 25),
                };
                for i in start..end.min(80 * 25) {
                    *vga_buffer.add(i) = color | (b' ' as u16);
                }
            }
            b'K' => { // Erase in Line
                let n = csi_param(0, 0);
                let (start, end) = match n {
                    1 => (row * 80, VGA_CURSOR + 1),
                    2 => (row * 80, row * 80 + 80),
                    _ => (VGA_CURSOR, row * 80 + 80),
                };
                for i in start..end.min(80 * 25) {
                    *vga_buffer.add(i) = color | (b' ' as u16);
                }
            }
            b'H' | b'f' => { // Cursor Position (1-indexed row;col)
                let r = csi_param(0, 1).saturating_sub(1) as usize;
                let c = csi_param(1, 1).saturating_sub(1) as usize;
                VGA_CURSOR = (r.min(24) * 80 + c.min(79)).min(80 * 25 - 1);
            }
            b'A' => { // Cursor Up
                let n = csi_param(0, 1) as usize;
                VGA_CURSOR = row.saturating_sub(n) * 80 + col;
            }
            b'B' => { // Cursor Down
                let n = csi_param(0, 1) as usize;
                VGA_CURSOR = (row + n).min(24) * 80 + col;
            }
            b'C' => { // Cursor Forward
                let n = csi_param(0, 1) as usize;
                VGA_CURSOR = row * 80 + (col + n).min(79);
            }
            b'D' => { // Cursor Back
                let n = csi_param(0, 1) as usize;
                VGA_CURSOR = row * 80 + col.saturating_sub(n);
            }
            _ => {
                // Unrecognized final byte (SGR 'm', DSR 'n', etc.) -
                // swallow silently rather than leaking as text.
            }
        }
        update_vga_hardware_cursor(VGA_CURSOR);
    }
}

pub fn update_vga_hardware_cursor(position: usize) {
    unsafe {
        outb(0x3D4, 0x0F);
        outb(0x3D5, (position & 0xFF) as u8);
        outb(0x3D4, 0x0E);
        outb(0x3D5, ((position >> 8) & 0xFF) as u8);
    }
}

pub fn write_vga_byte(byte: u8) {
    unsafe {
        let vga_buffer = 0xb8000 as *mut u16;
        let color = 0x0F00u16; // White on black

        // ANSI/VT100 escape sequence handling - consume ESC and CSI bytes
        // instead of letting them render as literal text (see ANSI_STATE
        // above for why this exists).
        match ANSI_STATE {
            ANSI_NORMAL => {
                if byte == 0x1B {
                    ANSI_STATE = ANSI_ESC;
                    return;
                }
            }
            ANSI_ESC => {
                if byte == b'[' {
                    ANSI_STATE = ANSI_CSI;
                    CSI_PARAM_COUNT = 0;
                    CSI_CUR_PARAM = 0;
                    CSI_HAS_DIGITS = false;
                    CSI_PARAMS = [0; 4];
                } else {
                    // Other two-byte escapes (ESC(B charset select, ESC=,
                    // ESC>, etc.) - consume the one byte and bail out, no
                    // rendering support needed for these yet.
                    ANSI_STATE = ANSI_NORMAL;
                }
                return;
            }
            ANSI_CSI => {
                if byte.is_ascii_digit() {
                    CSI_CUR_PARAM = CSI_CUR_PARAM.saturating_mul(10).saturating_add((byte - b'0') as u16);
                    CSI_HAS_DIGITS = true;
                } else if byte == b';' {
                    if CSI_PARAM_COUNT < 4 {
                        CSI_PARAMS[CSI_PARAM_COUNT] = CSI_CUR_PARAM;
                        CSI_PARAM_COUNT += 1;
                    }
                    CSI_CUR_PARAM = 0;
                    CSI_HAS_DIGITS = false;
                } else if (0x40..=0x7E).contains(&byte) {
                    if CSI_HAS_DIGITS && CSI_PARAM_COUNT < 4 {
                        CSI_PARAMS[CSI_PARAM_COUNT] = CSI_CUR_PARAM;
                        CSI_PARAM_COUNT += 1;
                    }
                    csi_dispatch(vga_buffer, color, byte);
                    ANSI_STATE = ANSI_NORMAL;
                }
                // Anything else mid-CSI (unexpected byte): just swallow it
                // and stay in CSI state until a valid final byte arrives.
                return;
            }
            _ => { ANSI_STATE = ANSI_NORMAL; }
        }
        
        if byte == b'\n' {
            let row = VGA_CURSOR / 80;
            VGA_CURSOR = (row + 1) * 80;
        } else if byte == b'\r' {
            let row = VGA_CURSOR / 80;
            VGA_CURSOR = row * 80;
        } else if byte == 8 { // Backspace
            if VGA_CURSOR > 0 {
                VGA_CURSOR -= 1;
                *vga_buffer.add(VGA_CURSOR) = color | (b' ' as u16);
            }
        } else if byte >= 32 && byte <= 126 { // Only printable ASCII
            if VGA_CURSOR < 80 * 25 {
                let offset = VGA_CURSOR;
                *vga_buffer.add(offset) = color | (byte as u16);
                VGA_CURSOR += 1;
            }
        }
        
        // Scroll if cursor goes off screen
        if VGA_CURSOR >= 80 * 25 {
            // Move rows 1..25 to 0..24
            for r in 1..25 {
                for c in 0..80 {
                    let src = r * 80 + c;
                    let dest = (r - 1) * 80 + c;
                    *vga_buffer.add(dest) = *vga_buffer.add(src);
                }
            }
            // Clear last row
            for c in 0..80 {
                let dest = 24 * 80 + c;
                *vga_buffer.add(dest) = color | (b' ' as u16);
            }
            VGA_CURSOR = 24 * 80;
        }
        
        update_vga_hardware_cursor(VGA_CURSOR);
    }
}

pub fn clear_vga() {
    unsafe {
        let vga_buffer = 0xb8000 as *mut u16;
        let color = 0x0F00u16;
        for i in 0..(80 * 25) {
            *vga_buffer.add(i) = color | (b' ' as u16);
        }
        VGA_CURSOR = 0;
        update_vga_hardware_cursor(VGA_CURSOR);
    }
}

pub fn write_serial_byte(byte: u8) {
    write_vga_byte(byte);
    
    while !is_transmit_empty() {}
    unsafe {
        outb(PORT_COM1, byte);
    }
}

fn is_serial_received() -> bool {
    unsafe { (inb(PORT_COM1 + 5) & 0x01) != 0 }
}

pub fn read_serial_byte() -> u8 {
    while !is_serial_received() {}
    unsafe { inb(PORT_COM1) }
}

pub fn write_serial_str(string: &str) {
    for &byte in string.as_bytes() {
        if byte == b'\n' {
            write_serial_byte(b'\r');
        }
        write_serial_byte(byte);
    }
}

pub fn write_hex(val: u64) {
    let chars = b"0123456789ABCDEF";
    write_serial_str("0x");
    for i in (0..16).rev() {
        let digit = ((val >> (i * 4)) & 0xF) as usize;
        write_serial_byte(chars[digit]);
    }
}

pub struct SerialWriter;

impl fmt::Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_serial_str(s);
        Ok(())
    }
}

// A global mutex-free serial print helper. Since we are single-core initially,
// we can just write directly.
pub fn print_serial(args: fmt::Arguments) {
    use core::fmt::Write;
    let mut writer = SerialWriter;
    writer.write_fmt(args).unwrap();
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::serial::print_serial(format_args!($($arg)*));
    };
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::print!("\n");
    };
    ($($arg:tt)*) => {
        $crate::print!("{}\n", format_args!($($arg)*));
    };
}
