// smoltcp integration over the polling virtio-net driver (src/virtio_net.rs).
// smoltcp owns ARP/IPv4/ICMP/UDP/TCP; this module only adapts its phy::Device
// trait to send_packet()/poll_recv() and owns the Interface + socket set.

use alloc::vec::Vec;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::socket::udp;
use smoltcp::socket::icmp;
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};

struct VirtioPhy;

struct VirtioRxToken(Vec<u8>);
struct VirtioTxToken;

impl RxToken for VirtioRxToken {
    fn consume<R, F>(mut self, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        f(&mut self.0)
    }
}

impl TxToken for VirtioTxToken {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = alloc::vec![0u8; len];
        let r = f(&mut buf);
        crate::virtio_net::send_packet(&buf);
        r
    }
}

impl Device for VirtioPhy {
    type RxToken<'a> = VirtioRxToken;
    type TxToken<'a> = VirtioTxToken;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        crate::virtio_net::poll_recv().map(|frame| (VirtioRxToken(frame), VirtioTxToken))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(VirtioTxToken)
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.max_transmission_unit = 1514;
        caps.medium = Medium::Ethernet;
        caps
    }
}

// QEMU SLIRP (`-netdev user`) defaults: guest network 10.0.2.0/24, gateway
// (and DNS) at 10.0.2.2. No DHCP client implemented - static config only.
const LOCAL_IP: [u8; 4] = [10, 0, 2, 15];
const PREFIX_LEN: u8 = 24;
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];

pub struct Net {
    phy: VirtioPhy,
    iface: Interface,
    sockets: SocketSet<'static>,
}

static mut NET: Option<Net> = None;

fn now() -> Instant {
    // PIT runs at 100Hz (see pic::init_pit) - 10ms per tick.
    let ticks = unsafe { crate::idt::TIMER_TICKS };
    Instant::from_millis((ticks * 10) as i64)
}

/// Bring up the smoltcp interface over the already-initialized virtio-net
/// device (virtio_net::init() must have returned true first).
pub fn init() -> bool {
    let mac = match crate::virtio_net::mac_address() {
        Some(m) => m,
        None => return false,
    };
    let hw_addr = HardwareAddress::Ethernet(EthernetAddress(mac));

    let mut phy = VirtioPhy;
    let config = Config::new(hw_addr);
    let mut iface = Interface::new(config, &mut phy, now());

    iface.update_ip_addrs(|addrs| {
        addrs
            .push(IpCidr::new(IpAddress::v4(LOCAL_IP[0], LOCAL_IP[1], LOCAL_IP[2], LOCAL_IP[3]), PREFIX_LEN))
            .ok();
    });
    iface
        .routes_mut()
        .add_default_ipv4_route(smoltcp::wire::Ipv4Address(GATEWAY_IP))
        .ok();

    let sockets = SocketSet::new(Vec::new());

    unsafe {
        NET = Some(Net { phy, iface, sockets });
    }
    true
}

pub fn is_up() -> bool {
    unsafe { (*core::ptr::addr_of!(NET)).is_some() }
}

/// Poll the interface: pulls queued RX frames through virtio_net,
/// advances TCP/UDP state machines, flushes any pending TX. Call this
/// periodically from the scheduler tick, same cadence as virtio_net's own
/// poll_recv() would otherwise need.
pub fn poll() {
    let net = match unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() } {
        Some(n) => n,
        None => return,
    };
    net.iface.poll(now(), &mut net.phy, &mut net.sockets);
}

pub fn add_udp_socket(socket: udp::Socket<'static>) -> Option<SocketHandle> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(net.sockets.add(socket))
}

pub fn add_tcp_socket(socket: tcp::Socket<'static>) -> Option<SocketHandle> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(net.sockets.add(socket))
}

pub fn with_udp_socket<R>(handle: SocketHandle, f: impl FnOnce(&mut udp::Socket<'static>) -> R) -> Option<R> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(f(net.sockets.get_mut::<udp::Socket>(handle)))
}

pub fn with_tcp_socket<R>(handle: SocketHandle, f: impl FnOnce(&mut tcp::Socket<'static>) -> R) -> Option<R> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(f(net.sockets.get_mut::<tcp::Socket>(handle)))
}

pub fn with_iface_and_sockets<R>(f: impl FnOnce(&mut Interface, &mut SocketSet<'static>) -> R) -> Option<R> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(f(&mut net.iface, &mut net.sockets))
}

pub fn add_icmp_socket(socket: icmp::Socket<'static>) -> Option<SocketHandle> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(net.sockets.add(socket))
}

pub fn with_icmp_socket<R>(handle: SocketHandle, f: impl FnOnce(&mut icmp::Socket<'static>) -> R) -> Option<R> {
    let net = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut() }?;
    Some(f(net.sockets.get_mut::<icmp::Socket>(handle)))
}
