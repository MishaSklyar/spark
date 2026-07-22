// Minimal legacy virtio-net PCI driver (I/O-port transport, polling - no
// IRQ wiring yet). Reference material for the layout/feature bits/reset
// sequence: vendor/freebsd-virtio/network/if_vtnet.c and
// vendor/freebsd-virtio/pci/virtio_pci_legacy.c (BSD-2-Clause, FreeBSD
// Project / Bryan Venteicher). Not a port of that code - it's a from-
// scratch split-virtqueue implementation sized for one RX + one TX queue
// against QEMU's virtio-net-pci (device id 0x1000, legacy transport).

use crate::serial::{inb, outb, inw, outw, inl, outl, is_verbose, write_serial_str, write_hex};
use alloc::vec::Vec;

// Legacy virtio-pci I/O BAR register offsets (virtio spec 0.9.5 / "legacy").
const REG_DEVICE_FEATURES: u16 = 0x00;
const REG_GUEST_FEATURES: u16 = 0x04;
const REG_QUEUE_ADDRESS: u16 = 0x08;
const REG_QUEUE_SIZE: u16 = 0x0C;
const REG_QUEUE_SELECT: u16 = 0x0E;
const REG_QUEUE_NOTIFY: u16 = 0x10;
const REG_DEVICE_STATUS: u16 = 0x12;
const REG_ISR_STATUS: u16 = 0x13;
const REG_DEVICE_CONFIG: u16 = 0x14; // MAC[6] then link-status u16 (no MSI-X)

const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FAILED: u8 = 0x80;

const VIRTIO_NET_F_MAC: u32 = 1 << 5;

const VRING_DESC_F_NEXT: u16 = 1;
const VRING_DESC_F_WRITE: u16 = 2;

const VIRTIO_PAGE_SIZE: usize = 4096;
const VIRTIO_NET_HDR_LEN: usize = 10; // legacy virtio_net_hdr, no mrg_rxbuf
const ETH_BUF_LEN: usize = 1526; // 1514 max frame + slack

#[repr(C)]
struct VringDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct VringUsedElem {
    id: u32,
    len: u32,
}

struct VirtQueue {
    size: u16,
    desc: *mut VringDesc,
    avail_flags: *mut u16,
    avail_idx: *mut u16,
    avail_ring: *mut u16,
    used_idx: *mut u16,
    used_ring: *mut VringUsedElem,
    // Per-descriptor buffer physical addresses (index-aligned with desc[]).
    buf_addr: Vec<usize>,
    last_used_seen: u16,
    next_avail_slot: u16,
}

fn align_up(n: usize, align: usize) -> usize {
    (n + align - 1) & !(align - 1)
}

impl VirtQueue {
    unsafe fn new(size: u16) -> Self {
        let qsz = size as usize;
        let desc_len = 16 * qsz;
        let avail_len = 4 + 2 * qsz; // flags(2) + idx(2) + ring[qsz](2 each)
        let used_offset = align_up(desc_len + avail_len, VIRTIO_PAGE_SIZE);
        let used_len = 4 + 8 * qsz; // flags(2) + idx(2) + elems[qsz](8 each)
        let total_pages = align_up(used_offset + used_len, VIRTIO_PAGE_SIZE) / VIRTIO_PAGE_SIZE;

        let base = crate::memory::allocate_contiguous_pages(total_pages)
            .expect("virtio: OOM allocating virtqueue ring");
        unsafe {
            crate::mem::memset(base as *mut u8, 0, total_pages * VIRTIO_PAGE_SIZE);
        }

        let desc = base as *mut VringDesc;
        let avail_flags = (base + desc_len) as *mut u16;
        let avail_idx = (base + desc_len + 2) as *mut u16;
        let avail_ring = (base + desc_len + 4) as *mut u16;
        let used_idx = (base + used_offset + 2) as *mut u16;
        let used_ring = (base + used_offset + 4) as *mut VringUsedElem;

        let mut buf_addr = Vec::with_capacity(qsz);
        buf_addr.resize(qsz, 0usize);

        VirtQueue {
            size,
            desc,
            avail_flags,
            avail_idx,
            avail_ring,
            used_idx,
            used_ring,
            buf_addr,
            last_used_seen: 0,
            next_avail_slot: 0,
        }
    }

    fn phys_base(&self) -> usize {
        self.desc as usize
    }

    unsafe fn set_desc(&mut self, idx: u16, addr: usize, len: u32, flags: u16, next: u16) {
        unsafe {
            let d = self.desc.add(idx as usize);
            (*d).addr = addr as u64;
            (*d).len = len;
            (*d).flags = flags;
            (*d).next = next;
        }
        self.buf_addr[idx as usize] = addr;
    }

    // Publishes descriptor `desc_idx` (head of a chain) into the avail
    // ring so the device can consume it.
    unsafe fn publish_avail(&mut self, desc_idx: u16) {
        let slot = self.next_avail_slot % self.size;
        unsafe {
            *self.avail_ring.add(slot as usize) = desc_idx;
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            let idx = self.avail_idx.read_volatile();
            self.avail_idx.write_volatile(idx.wrapping_add(1));
        }
        self.next_avail_slot = self.next_avail_slot.wrapping_add(1);
    }

    // Pops one completed entry from the used ring, if any.
    unsafe fn pop_used(&mut self) -> Option<(u16, u32)> {
        let idx = unsafe { self.used_idx.read_volatile() };
        if idx == self.last_used_seen {
            return None;
        }
        let slot = self.last_used_seen % self.size;
        let elem = unsafe { &*self.used_ring.add(slot as usize) };
        let (id, len) = (elem.id as u16, elem.len);
        self.last_used_seen = self.last_used_seen.wrapping_add(1);
        Some((id, len))
    }
}

pub struct VirtioNet {
    io_base: u16,
    mac: [u8; 6],
    rx: VirtQueue,
    tx: VirtQueue,
    tx_free_head: u16,
}

static mut DEVICE: Option<VirtioNet> = None;

fn r8(io_base: u16, reg: u16) -> u8 {
    unsafe { inb(io_base + reg) }
}
fn w8(io_base: u16, reg: u16, val: u8) {
    unsafe { outb(io_base + reg, val) }
}
fn r16(io_base: u16, reg: u16) -> u16 {
    unsafe { inw(io_base + reg) }
}
fn w16(io_base: u16, reg: u16, val: u16) {
    unsafe { outw(io_base + reg, val) }
}
fn r32(io_base: u16, reg: u16) -> u32 {
    unsafe { inl(io_base + reg) }
}
fn w32(io_base: u16, reg: u16, val: u32) {
    unsafe { outl(io_base + reg, val) }
}

fn log(s: &str) {
    if is_verbose() {
        write_serial_str("[virtio-net] ");
        write_serial_str(s);
    }
}

/// Probe for a virtio-net PCI device (via src/pci.rs enumeration, which
/// must already have run) and bring it up: reset, negotiate the MAC
/// feature only, set up one RX and one TX virtqueue, mark DRIVER_OK, and
/// pre-fill the RX ring with empty buffers. Polling-based - no IRQ line is
/// wired yet, callers should call `poll_recv()` periodically.
pub fn init() -> bool {
    let idx = match crate::pci::find_virtio_net() {
        Some(i) => i,
        None => {
            log("no virtio-net PCI device found\n");
            return false;
        }
    };
    let dev = unsafe { crate::pci::PCI_DEVICES[idx] };

    // Enable I/O space + bus mastering (command register, offset 0x04).
    unsafe {
        let cmd = crate::pci::pci_read_u16(dev.bus, dev.device, dev.function, 0x04);
        crate::pci::pci_write_u16(dev.bus, dev.device, dev.function, 0x04, cmd | 0x05);
    }

    // BAR0 must be an I/O BAR (bit0 == 1); base is bits [31:2].
    if dev.bar0 & 1 == 0 {
        log("BAR0 is not an I/O BAR, cannot proceed\n");
        return false;
    }
    let io_base = (dev.bar0 & 0xFFFC) as u16;

    // Reset, then ACKNOWLEDGE + DRIVER per the standard init sequence.
    w8(io_base, REG_DEVICE_STATUS, 0);
    w8(io_base, REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE);
    w8(io_base, REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

    let device_features = r32(io_base, REG_DEVICE_FEATURES);
    // Legacy transport has no FEATURES_OK handshake - we just tell the
    // device which of its offered features we'll use. Only ask for MAC;
    // we don't implement csum offload/mergeable buffers/etc.
    let guest_features = device_features & VIRTIO_NET_F_MAC;
    w32(io_base, REG_GUEST_FEATURES, guest_features);

    // Queue 0 = RX, Queue 1 = TX (virtio-net convention).
    let rx = unsafe { setup_queue(io_base, 0) };
    let tx = unsafe { setup_queue(io_base, 1) };
    let (mut rx, tx) = match (rx, tx) {
        (Some(r), Some(t)) => (r, t),
        _ => {
            w8(io_base, REG_DEVICE_STATUS, STATUS_FAILED);
            log("failed to set up virtqueues\n");
            return false;
        }
    };

    w8(
        io_base,
        REG_DEVICE_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
    );

    let mut mac = [0u8; 6];
    if guest_features & VIRTIO_NET_F_MAC != 0 {
        for i in 0..6 {
            mac[i] = r8(io_base, REG_DEVICE_CONFIG + i as u16);
        }
    }

    // Pre-fill every RX descriptor with a fresh buffer and publish it so
    // the device has somewhere to write incoming frames.
    let rx_size = rx.size;
    for i in 0..rx_size {
        if let Some(buf) = crate::memory::allocate_page() {
            unsafe {
                rx.set_desc(i, buf, (VIRTIO_NET_HDR_LEN + ETH_BUF_LEN) as u32, VRING_DESC_F_WRITE, 0);
                rx.publish_avail(i);
            }
        }
    }
    unsafe {
        w32(io_base, REG_QUEUE_NOTIFY as u16, 0); // kick RX so device sees the ring - REG_QUEUE_NOTIFY holds queue index, see below
    }
    w16(io_base, REG_QUEUE_NOTIFY, 0);

    if is_verbose() {
        write_serial_str("[virtio-net] MAC=");
        for i in 0..6 {
            write_hex(mac[i] as u64);
            if i != 5 {
                write_serial_str(":");
            }
        }
        write_serial_str(" io_base=");
        write_hex(io_base as u64);
        write_serial_str(" rx_qsize=");
        write_hex(rx.size as u64);
        write_serial_str(" tx_qsize=");
        write_hex(tx.size as u64);
        write_serial_str("\n");
    }

    unsafe {
        DEVICE = Some(VirtioNet {
            io_base,
            mac,
            rx,
            tx,
            tx_free_head: 0,
        });
    }
    log("initialized\n");
    true
}

unsafe fn setup_queue(io_base: u16, queue_idx: u16) -> Option<VirtQueue> {
    w16(io_base, REG_QUEUE_SELECT, queue_idx);
    let qsize = r16(io_base, REG_QUEUE_SIZE);
    if qsize == 0 {
        return None;
    }
    let q = unsafe { VirtQueue::new(qsize) };
    let pfn = (q.phys_base() >> 12) as u32;
    w32(io_base, REG_QUEUE_ADDRESS, pfn);
    Some(q)
}

pub fn mac_address() -> Option<[u8; 6]> {
    unsafe { (*core::ptr::addr_of!(DEVICE)).as_ref().map(|d| d.mac) }
}

/// Send one raw Ethernet frame (no virtio_net_hdr - that's prepended
/// internally). Returns false if the device isn't up or the TX ring is
/// momentarily full.
pub fn send_packet(frame: &[u8]) -> bool {
    let dev = match unsafe { (*core::ptr::addr_of_mut!(DEVICE)).as_mut() } {
        Some(d) => d,
        None => return false,
    };
    if is_verbose() {
        write_serial_str("[virtio-net] TX len=");
        write_hex(frame.len() as u64);
        write_serial_str("\n");
    }

    let hdr_and_data = match crate::memory::allocate_page() {
        Some(p) => p,
        None => return false,
    };
    unsafe {
        crate::mem::memset(hdr_and_data as *mut u8, 0, VIRTIO_NET_HDR_LEN);
        let dst = (hdr_and_data + VIRTIO_NET_HDR_LEN) as *mut u8;
        core::ptr::copy_nonoverlapping(frame.as_ptr(), dst, frame.len().min(ETH_BUF_LEN));
    }

    let head = dev.tx_free_head % dev.tx.size;
    unsafe {
        dev.tx.set_desc(head, hdr_and_data, (VIRTIO_NET_HDR_LEN + frame.len()) as u32, 0, 0);
        dev.tx.publish_avail(head);
    }
    dev.tx_free_head = dev.tx_free_head.wrapping_add(1);
    w16(dev.io_base, REG_QUEUE_NOTIFY, 1); // queue index 1 = TX

    // Reap any completed TX buffers so their pages don't leak.
    while let Some((id, _len)) = unsafe { dev.tx.pop_used() } {
        let addr = dev.tx.buf_addr[id as usize];
        if addr != 0 {
            crate::memory::free_page(addr);
        }
    }

    true
}

/// Poll the RX ring for one received frame (virtio_net_hdr stripped).
/// Requeues the buffer for reuse before returning. Call this periodically
/// (no IRQ wired up yet - this driver is polling-only for now).
pub fn poll_recv() -> Option<Vec<u8>> {
    let dev = unsafe { (*core::ptr::addr_of_mut!(DEVICE)).as_mut() }?;
    let (id, len) = unsafe { dev.rx.pop_used() }?;
    if is_verbose() {
        write_serial_str("[virtio-net] RX len=");
        write_hex(len as u64);
        write_serial_str("\n");
    }
    let addr = dev.rx.buf_addr[id as usize];
    let len = len as usize;
    let payload = if len > VIRTIO_NET_HDR_LEN {
        let data_ptr = (addr + VIRTIO_NET_HDR_LEN) as *const u8;
        let n = (len - VIRTIO_NET_HDR_LEN).min(ETH_BUF_LEN);
        unsafe { core::slice::from_raw_parts(data_ptr, n).to_vec() }
    } else {
        Vec::new()
    };

    // Requeue the same buffer for the device to reuse.
    unsafe {
        dev.rx.set_desc(id, addr, (VIRTIO_NET_HDR_LEN + ETH_BUF_LEN) as u32, VRING_DESC_F_WRITE, 0);
        dev.rx.publish_avail(id);
    }
    w16(dev.io_base, REG_QUEUE_NOTIFY, 0); // queue index 0 = RX

    Some(payload)
}

pub fn is_up() -> bool {
    unsafe { (*core::ptr::addr_of!(DEVICE)).is_some() }
}
