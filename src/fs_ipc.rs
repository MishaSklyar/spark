// Hurd-style filesystem translator IPC.
//
// Instead of linking a filesystem driver into the kernel (the FreeBSD
// ext2fs vnode/VOP/buffer-cache route explored and abandoned - too tightly
// coupled to FreeBSD's own kernel internals), the real filesystem logic
// lives in a userspace "translator" process. The kernel only provides:
//   - a synchronous request/reply rendezvous (this file)
//   - raw disk block access, gated to the translator (src/syscall.rs
//     sys_disk_read/sys_disk_write)
//
// Single translator, single mountpoint, synchronous, cooperative-yield
// based (this kernel's scheduler is cooperative - see process::schedule -
// so blocking here just means "spin calling schedule() until the other
// side flips the flag", same idiom already used by sys_wait4).
//
// Cross-process copy problem: a syscall handler runs with the *calling*
// process's CR3 still active (this kernel's syscalls dereference user
// pointers directly - see sys_write). So the caller's request bytes and
// the translator's reply bytes are never valid to touch from the other
// side's syscall context. Fix: bounce everything through this static
// buffer, which lives in the kernel's own identity-mapped low memory and
// is therefore reachable regardless of which process's page table is
// active.

pub const FS_SCRATCH_SIZE: usize = 4096;

static mut FS_SCRATCH: [u8; FS_SCRATCH_SIZE] = [0; FS_SCRATCH_SIZE];
static mut REQUEST_LEN: usize = 0;
static mut REQUEST_PENDING: bool = false;
static mut REPLY_LEN: usize = 0;
static mut REPLY_READY: bool = false;

/// Registered once the translator process calls sys_fs_wait_request for
/// the first time. Lets the kernel tell "no translator mounted yet" apart
/// from "translator busy" and fall back to the built-in read-only ext4.rs
/// path during boot before the translator has started.
static mut TRANSLATOR_PID: Option<usize> = None;

pub fn translator_registered() -> bool {
    unsafe { core::ptr::addr_of!(TRANSLATOR_PID).read().is_some() }
}

/// Called by the kernel-side VFS (src/vfs.rs) to make a request of the
/// translator. `request` is copied into the scratch buffer, the
/// translator is woken (it was cooperatively yielding in
/// sys_fs_wait_request), and this call spins (yielding) until the
/// translator answers via sys_fs_reply. Returns the number of reply bytes
/// written into `reply_buf` (truncated to reply_buf.len() if needed).
pub fn fs_translator_call(request: &[u8], reply_buf: &mut [u8]) -> usize {
    unsafe {
        assert!(request.len() <= FS_SCRATCH_SIZE, "fs_ipc request too large");

        let scratch = &mut *core::ptr::addr_of_mut!(FS_SCRATCH);
        scratch[..request.len()].copy_from_slice(request);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REQUEST_LEN), request.len());
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REPLY_READY), false);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REQUEST_PENDING), true);

        while !core::ptr::read_volatile(core::ptr::addr_of!(REPLY_READY)) {
            crate::process::schedule();
        }

        let reply_len = core::ptr::read_volatile(core::ptr::addr_of!(REPLY_LEN));
        let n = core::cmp::min(reply_len, reply_buf.len());
        reply_buf[..n].copy_from_slice(&scratch[..n]);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REPLY_READY), false);
        n
    }
}

/// sys_fs_wait_request body (src/syscall.rs). Translator calls this in a
/// loop: blocks (cooperative yield) until a request is pending, copies it
/// into the translator's own buffer, returns the length.
pub fn wait_request(buf: &mut [u8]) -> usize {
    unsafe {
        let pid = (*crate::process::get_current_process()).pid;
        core::ptr::write_volatile(core::ptr::addr_of_mut!(TRANSLATOR_PID), Some(pid));

        while !core::ptr::read_volatile(core::ptr::addr_of!(REQUEST_PENDING)) {
            crate::process::schedule();
        }

        let scratch = &*core::ptr::addr_of!(FS_SCRATCH);
        let len = core::ptr::read_volatile(core::ptr::addr_of!(REQUEST_LEN));
        let n = core::cmp::min(len, buf.len());
        buf[..n].copy_from_slice(&scratch[..n]);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REQUEST_PENDING), false);
        n
    }
}

/// sys_fs_reply body. Translator calls this once it has produced a
/// result; wakes whichever caller is spinning in fs_translator_call.
pub fn reply(buf: &[u8]) -> usize {
    unsafe {
        assert!(buf.len() <= FS_SCRATCH_SIZE, "fs_ipc reply too large");
        let scratch = &mut *core::ptr::addr_of_mut!(FS_SCRATCH);
        scratch[..buf.len()].copy_from_slice(buf);
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REPLY_LEN), buf.len());
        core::ptr::write_volatile(core::ptr::addr_of_mut!(REPLY_READY), true);
        buf.len()
    }
}

// --- wire protocol (must byte-match userspace/ext2_proto.h exactly) ---
//
// struct fs_request { u32 op; u32 inode; u64 offset; u32 len; char data[4032]; }
//   offsets: op@0 inode@4 offset@8 len@16 data@20 -> size 4052, padded to
//   4056 for the u64 field's 8-byte alignment (matches C compiler layout).
// struct fs_reply { i32 status; u32 inode; u64 size; u32 mode; u32 len; char data[4032]; }
//   offsets: status@0 inode@4 size@8 mode@16 len@20 data@24 -> size 4056.
//
// Encoding/decoding done by hand at fixed byte offsets (not #[repr(C)])
// so there's no risk of Rust and the musl-gcc-compiled C side disagreeing
// about padding rules across the language boundary.

pub const REQ_SIZE: usize = 4056;
pub const REP_SIZE: usize = 4056;
const REQ_DATA_OFF: usize = 20;
const REQ_DATA_CAP: usize = REQ_SIZE - REQ_DATA_OFF;
const REP_DATA_OFF: usize = 24;
const REP_DATA_CAP: usize = REP_SIZE - REP_DATA_OFF;

pub const FS_OP_LOOKUP: u32 = 1;
pub const FS_OP_READ: u32 = 2;
pub const FS_OP_WRITE: u32 = 3;
pub const FS_OP_READDIR: u32 = 4;
#[allow(dead_code)]
pub const FS_OP_GETATTR: u32 = 5;
pub const FS_OP_CREATE: u32 = 6;
pub const FS_OP_TRUNCATE: u32 = 7;

pub fn build_request(op: u32, inode: u32, offset: u64, len: u32, data: &[u8]) -> [u8; REQ_SIZE] {
    let mut buf = [0u8; REQ_SIZE];
    buf[0..4].copy_from_slice(&op.to_le_bytes());
    buf[4..8].copy_from_slice(&inode.to_le_bytes());
    buf[8..16].copy_from_slice(&offset.to_le_bytes());
    buf[16..20].copy_from_slice(&len.to_le_bytes());
    let n = core::cmp::min(data.len(), REQ_DATA_CAP);
    buf[REQ_DATA_OFF..REQ_DATA_OFF + n].copy_from_slice(&data[..n]);
    buf
}

pub struct Reply {
    pub status: i32,
    pub inode: u32,
    pub size: u64,
    pub mode: u32,
    pub len: u32,
    pub data: [u8; REP_DATA_CAP],
}

pub fn parse_reply(buf: &[u8]) -> Reply {
    let status = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let inode = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let mut size_b = [0u8; 8];
    size_b.copy_from_slice(&buf[8..16]);
    let size = u64::from_le_bytes(size_b);
    let mode = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
    let len = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);
    let mut data = [0u8; REP_DATA_CAP];
    let n = core::cmp::min(len as usize, REP_DATA_CAP);
    data[..n].copy_from_slice(&buf[REP_DATA_OFF..REP_DATA_OFF + n]);
    Reply { status, inode, size, mode, len, data }
}

/// Convenience wrapper: build a request, round-trip through the
/// translator, parse the reply. `data` is the request payload (path for
/// LOOKUP, write bytes for WRITE, unused otherwise).
pub fn call(op: u32, inode: u32, offset: u64, len: u32, data: &[u8]) -> Reply {
    let req = build_request(op, inode, offset, len, data);
    let mut rep_buf = [0u8; REP_SIZE];
    fs_translator_call(&req, &mut rep_buf);
    parse_reply(&rep_buf)
}
