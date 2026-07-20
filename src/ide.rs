const ATA_PORT_DATA: u16 = 0x1F0;
const ATA_PORT_FEATURES: u16 = 0x1F1;
const ATA_PORT_SECTOR_COUNT: u16 = 0x1F2;
const ATA_PORT_LBA_LOW: u16 = 0x1F3;
const ATA_PORT_LBA_MID: u16 = 0x1F4;
const ATA_PORT_LBA_HIGH: u16 = 0x1F5;
const ATA_PORT_DRIVE_SELECT: u16 = 0x1F6;
const ATA_PORT_COMMAND_STATUS: u16 = 0x1F7;

pub unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    unsafe {
        core::arch::asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    val
}

// Read one sector (512 bytes) from the primary master ATA disk using LBA28 PIO mode
pub fn ata_read_sector(lba: u32, buffer: &mut [u8; 512]) {
    unsafe {
        // Send drive select (0xE0 | top 4 bits of LBA)
        let drive = 0xE0 | ((lba >> 24) & 0x0F) as u8;
        crate::serial::outb(ATA_PORT_DRIVE_SELECT, drive);

        // Write sector count (1) and LBA address
        crate::serial::outb(ATA_PORT_FEATURES, 0x00);
        crate::serial::outb(ATA_PORT_SECTOR_COUNT, 1);
        crate::serial::outb(ATA_PORT_LBA_LOW, (lba & 0xFF) as u8);
        crate::serial::outb(ATA_PORT_LBA_MID, ((lba >> 8) & 0xFF) as u8);
        crate::serial::outb(ATA_PORT_LBA_HIGH, ((lba >> 16) & 0xFF) as u8);

        // Send READ command (0x20)
        crate::serial::outb(ATA_PORT_COMMAND_STATUS, 0x20);

        // Poll status register
        loop {
            let status = crate::serial::inb(ATA_PORT_COMMAND_STATUS);
            // Wait while busy (BSY, bit 7 is set)
            if (status & 0x80) != 0 {
                continue;
            }
            // Check if data request ready (DRQ, bit 3 is set)
            if (status & 0x08) != 0 {
                break;
            }
            // Check if fault (DF, bit 5) or error (ERR, bit 0)
            if (status & 0x21) != 0 {
                panic!("ATA Controller Error status: 0x{:02X}", status);
            }
        }

        // Read 256 words (512 bytes)
        let buf_ptr = buffer.as_mut_ptr() as *mut u16;
        for i in 0..256 {
            let word = inw(ATA_PORT_DATA);
            *buf_ptr.add(i) = word;
        }
    }
}
