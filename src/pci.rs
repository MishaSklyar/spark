// PCI bus enumeration via legacy I/O-port config space (0xCF8/0xCFC).
// No MMCONFIG/ECAM — default QEMU i440fx machine.

use crate::serial::{inb, inl, outb, outl, is_verbose};

const CONFIG_ADDR: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

fn pci_address(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    (1 << 31)
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset as u32) & 0xFC)
}

pub unsafe fn pci_read_u32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let addr = pci_address(bus, device, function, offset);
    unsafe {
        outl(CONFIG_ADDR, addr);
        inl(CONFIG_DATA)
    }
}

pub unsafe fn pci_read_u16(bus: u8, device: u8, function: u8, offset: u8) -> u16 {
    let val = unsafe { pci_read_u32(bus, device, function, offset) };
    ((val >> ((offset & 2) * 8)) & 0xFFFF) as u16
}

pub unsafe fn pci_read_u8(bus: u8, device: u8, function: u8, offset: u8) -> u8 {
    let val = unsafe { pci_read_u32(bus, device, function, offset) };
    ((val >> ((offset & 3) * 8)) & 0xFF) as u8
}

pub unsafe fn pci_write_u32(bus: u8, device: u8, function: u8, offset: u8, val: u32) {
    let addr = pci_address(bus, device, function, offset);
    unsafe {
        outl(CONFIG_ADDR, addr);
        outl(CONFIG_DATA, val);
    }
}

pub unsafe fn pci_write_u16(bus: u8, device: u8, function: u8, offset: u8, val: u16) {
    let addr = pci_address(bus, device, function, offset);
    unsafe {
        outl(CONFIG_ADDR, addr);
        // Read-modify-write
        let old = inl(CONFIG_DATA);
        let shift = (offset & 2) * 8;
        let new = (old & !(0xFFFF << shift)) | ((val as u32) << shift);
        outl(CONFIG_DATA, new);
    }
}

#[derive(Copy, Clone)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub irq_line: u8,
    pub bar0: u32,
    pub bar1: u32,
    pub bar2: u32,
    pub bar3: u32,
    pub bar4: u32,
    pub bar5: u32,
}

impl PciDevice {
    const fn default() -> Self {
        PciDevice {
            bus: 0,
            device: 0,
            function: 0,
            vendor_id: 0xFFFF,
            device_id: 0,
            class: 0,
            subclass: 0,
            prog_if: 0,
            irq_line: 0,
            bar0: 0,
            bar1: 0,
            bar2: 0,
            bar3: 0,
            bar4: 0,
            bar5: 0,
        }
    }

    pub fn is_virtio_net(&self) -> bool {
        self.vendor_id == 0x1AF4
            && (self.device_id == 0x1000 || self.device_id == 0x1041)
    }
}

// Persistent storage for discovered devices.
pub static mut PCI_DEVICES: [PciDevice; 32] = [PciDevice::default(); 32];
pub static mut PCI_DEVICE_COUNT: usize = 0;

/// Scan all PCI buses/devices/functions. Returns number of devices found.
pub unsafe fn pci_enumerate() -> usize {
    let mut count = 0usize;

    if is_verbose() {
        crate::serial::write_serial_str("[pci] Scanning PCI bus...\n");
    }

    for bus in 0..=255u16 {
        for device in 0..32u16 {
            let vendor = unsafe { pci_read_u16(bus as u8, device as u8, 0, 0x00) };
            if vendor == 0xFFFF {
                continue; // No device
            }

            let device_id = unsafe { pci_read_u16(bus as u8, device as u8, 0, 0x02) };
            let class_rev = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x08) };
            let class = ((class_rev >> 24) & 0xFF) as u8;
            let subclass = ((class_rev >> 16) & 0xFF) as u8;
            let prog_if = ((class_rev >> 8) & 0xFF) as u8;
            let irq_line = unsafe { pci_read_u8(bus as u8, device as u8, 0, 0x3C) };

            let bar0 = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x10) };
            let bar1 = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x14) };
            let bar2 = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x18) };
            let bar3 = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x1C) };
            let bar4 = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x20) };
            let bar5 = unsafe { pci_read_u32(bus as u8, device as u8, 0, 0x24) };

            if is_verbose() {
                crate::serial::write_serial_str("[pci] ");
                crate::serial::write_serial_str("BDF=");
                crate::serial::write_hex(bus as u64);
                crate::serial::write_serial_str(":");
                crate::serial::write_hex(device as u64);
                crate::serial::write_serial_str(":0");
                crate::serial::write_serial_str(" vendor=");
                crate::serial::write_hex(vendor as u64);
                crate::serial::write_serial_str(" dev=");
                crate::serial::write_hex(device_id as u64);
                crate::serial::write_serial_str(" class=");
                crate::serial::write_hex(class as u64);
                crate::serial::write_serial_str(".");
                crate::serial::write_hex(subclass as u64);
                crate::serial::write_serial_str(" irq=");
                crate::serial::write_hex(irq_line as u64);
                crate::serial::write_serial_str(" bar0=");
                crate::serial::write_hex(bar0 as u64);
                crate::serial::write_serial_str("\n");
            }

            if count < 32 {
                PCI_DEVICES[count] = PciDevice {
                    bus: bus as u8,
                    device: device as u8,
                    function: 0,
                    vendor_id: vendor,
                    device_id,
                    class,
                    subclass,
                    prog_if,
                    irq_line,
                    bar0,
                    bar1,
                    bar2,
                    bar3,
                    bar4,
                    bar5,
                };
                count += 1;
            }

            // Check multifunction
            let header_type = unsafe { pci_read_u8(bus as u8, device as u8, 0, 0x0E) };
            if header_type & 0x80 != 0 {
                // Multifunction: scan functions 1-7
                for func in 1..8u8 {
                    let v = unsafe { pci_read_u16(bus as u8, device as u8, func, 0x00) };
                    if v == 0xFFFF {
                        continue;
                    }
                    let d = unsafe { pci_read_u16(bus as u8, device as u8, func, 0x02) };
                    let cr = unsafe { pci_read_u32(bus as u8, device as u8, func, 0x08) };
                    let irq = unsafe { pci_read_u8(bus as u8, device as u8, func, 0x3C) };
                    let b0 = unsafe { pci_read_u32(bus as u8, device as u8, func, 0x10) };

                    if is_verbose() {
                        crate::serial::write_serial_str("[pci] ");
                        crate::serial::write_serial_str("BDF=");
                        crate::serial::write_hex(bus as u64);
                        crate::serial::write_serial_str(":");
                        crate::serial::write_hex(device as u64);
                        crate::serial::write_serial_str(":");
                        crate::serial::write_hex(func as u64);
                        crate::serial::write_serial_str(" vendor=");
                        crate::serial::write_hex(v as u64);
                        crate::serial::write_serial_str(" dev=");
                        crate::serial::write_hex(d as u64);
                        crate::serial::write_serial_str(" irq=");
                        crate::serial::write_hex(irq as u64);
                        crate::serial::write_serial_str(" bar0=");
                        crate::serial::write_hex(b0 as u64);
                        crate::serial::write_serial_str("\n");
                    }

                    if count < 32 {
                        PCI_DEVICES[count] = PciDevice {
                            bus: bus as u8,
                            device: device as u8,
                            function: func,
                            vendor_id: v,
                            device_id: d,
                            class: ((cr >> 24) & 0xFF) as u8,
                            subclass: ((cr >> 16) & 0xFF) as u8,
                            prog_if: ((cr >> 8) & 0xFF) as u8,
                            irq_line: irq,
                            bar0: b0,
                            ..PciDevice::default()
                        };
                        count += 1;
                    }
                }
            }
        }
    }

    unsafe { PCI_DEVICE_COUNT = count; }

    if is_verbose() {
        crate::serial::write_serial_str("[pci] Found ");
        crate::serial::write_hex(count as u64);
        crate::serial::write_serial_str(" device(s)\n");
    }

    count
}

/// Find the virtio-net PCI device. Returns index into PCI_DEVICES or None.
pub fn find_virtio_net() -> Option<usize> {
    let count = unsafe { PCI_DEVICE_COUNT };
    for i in 0..count {
        if unsafe { PCI_DEVICES[i].is_virtio_net() } {
            return Some(i);
        }
    }
    None
}
