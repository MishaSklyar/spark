const PIC1_COMMAND: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_COMMAND: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

pub fn init_pic() {
    unsafe {
        // Save masks (unused but read to clear state if needed)
        let _mask1 = crate::serial::inb(PIC1_DATA);
        let _mask2 = crate::serial::inb(PIC2_DATA);

        // Starts the initialization sequence (in cascade mode)
        crate::serial::outb(PIC1_COMMAND, 0x11);
        crate::serial::outb(PIC2_COMMAND, 0x11);

        // ICW2: Vector offset
        crate::serial::outb(PIC1_DATA, 0x20); // Master PIC vector offset (32)
        crate::serial::outb(PIC2_DATA, 0x28); // Slave PIC vector offset (40)

        // ICW3: Tell Master PIC that there is a slave PIC at IRQ2 (0000 0100)
        crate::serial::outb(PIC1_DATA, 0x04);
        // ICW3: Tell Slave PIC its cascade identity (0000 0010)
        crate::serial::outb(PIC2_DATA, 0x02);

        // ICW4: Enable 8086 mode
        crate::serial::outb(PIC1_DATA, 0x01);
        crate::serial::outb(PIC2_DATA, 0x01);

        // Restore masks (or enable specific IRQs)
        // Enable IRQ0 (Timer) and IRQ1 (Keyboard) on master PIC.
        // Disable all other IRQs initially.
        // Bit 0 = IRQ0 (0 = enabled, 1 = masked).
        // Bit 1 = IRQ1 (0 = enabled, 1 = masked).
        // Bit 2 = Cascade line to slave PIC (must be enabled (0) to hear from slave PIC!).
        crate::serial::outb(PIC1_DATA, 0xFC); // 1111 1100 -> IRQ0, IRQ1 enabled, IRQ2 cascade enabled
        crate::serial::outb(PIC2_DATA, 0xFF); // All slave IRQs masked (disabled)

        init_pit();
    }
}

fn init_pit() {
    unsafe {
        // Mode 3 (square wave), Channel 0, LSB then MSB
        crate::serial::outb(0x43, 0x36);
        // Divisor for 100Hz: 1193182 / 100 = 11931 (0x2E9B)
        crate::serial::outb(0x40, 0x9B); // Low byte
        crate::serial::outb(0x40, 0x2E); // High byte
    }
}
