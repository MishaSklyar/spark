use crate::ide::ata_read_sector;
use alloc::vec::Vec;
use alloc::string::String;

// Ext4 constants
const SUPERBLOCK_OFFSET: usize = 1024;
const EXT4_MAGIC: u16 = 0xEF53;
const EXT4_EXTENTS_MAGIC: u16 = 0xF30A;

#[repr(C, packed)]
struct Superblock {
    s_inodes_count: u32,
    s_blocks_count_lo: u32,
    s_r_blocks_count_lo: u32,
    s_free_blocks_count_lo: u32,
    s_free_inodes_count_lo: u32,
    s_first_data_block: u32,
    s_log_block_size: u32,
    s_log_cluster_size: u32,
    s_blocks_per_group: u32,
    s_clusters_per_group: u32,
    s_inodes_per_group: u32,
    s_mtime: u32,
    s_wtime: u32,
    s_mnt_count: u16,
    s_max_mnt_count: u16,
    s_magic: u16,
    // Add rest of variables up to inode size
    s_state: u16,
    s_errors: u16,
    s_minor_rev_level: u16,
    s_lastcheck: u32,
    s_checkinterval: u32,
    s_creator_os: u32,
    s_rev_level: u32,
    s_def_resuid: u16,
    s_def_resgid: u16,
    s_first_ino: u32,
    s_inode_size: u16,
    // We don't need the rest of the 1024 bytes fields mapped explicitly in the struct,
    // we can just read from the buffer by offsets.
}

#[repr(C, packed)]
struct GroupDescriptor32 {
    bg_block_bitmap_lo: u32,
    bg_inode_bitmap_lo: u32,
    bg_inode_table_lo: u32,
    bg_free_blocks_count_lo: u16,
    bg_free_inodes_count_lo: u16,
    bg_used_dirs_count_lo: u16,
    bg_flags: u16,
    bg_exclude_bitmap_lo: u32,
    bg_block_bitmap_csum_lo: u16,
    bg_inode_bitmap_csum_lo: u16,
    bg_itable_unused_lo: u16,
    bg_checksum: u16,
}

#[repr(C, packed)]
pub struct Ext4Inode {
    pub i_mode: u16,
    pub i_uid: u16,
    pub i_size_lo: u32,
    pub i_atime: u32,
    pub i_ctime: u32,
    pub i_mtime: u32,
    pub i_dtime: u32,
    pub i_gid: u16,
    pub i_links_count: u16,
    pub i_blocks_lo: u32,
    pub i_flags: u32,
    pub i_osd1: u32,
    pub i_block: [u8; 60], // Extent tree or block pointers
    pub i_generation: u32,
    pub i_file_acl_lo: u32,
    pub i_size_high: u32,
    pub i_obso_faddr: u32,
    pub i_osd2: [u8; 12],
}

#[repr(C, packed)]
struct ExtentHeader {
    eh_magic: u16,
    eh_entries: u16,
    eh_max: u16,
    eh_depth: u16,
    eh_generation: u32,
}

#[repr(C, packed)]
struct Extent {
    ee_block: u32,
    ee_len: u16,
    ee_start_hi: u16,
    ee_start_lo: u32,
}

#[repr(C, packed)]
struct ExtentIdx {
    ei_block: u32,
    ei_leaf_lo: u32,
    ei_leaf_hi: u16,
    ei_unused: u16,
}

#[repr(C, packed)]
struct DirEntry {
    inode: u32,
    rec_len: u16,
    name_len: u8,
    file_type: u8,
}

pub struct Ext4 {
    block_size: usize,
    inodes_per_group: usize,
    blocks_per_group: usize,
    inode_size: usize,
    desc_size: usize,
}

static mut EXT4_FS: Option<Ext4> = None;

impl Ext4 {
    pub fn init() {
        // Read superblock (block 0, offset 1024, so sectors 2 and 3)
        let mut buf1 = [0u8; 512];
        let mut buf2 = [0u8; 512];
        ata_read_sector(2, &mut buf1);
        ata_read_sector(3, &mut buf2);

        // Combine sector 2 and 3 into superblock buffer
        let mut sb_buf = [0u8; 1024];
        sb_buf[0..512].copy_from_slice(&buf1);
        sb_buf[512..1024].copy_from_slice(&buf2);

        // The superblock structure starts at offset 1024 bytes on the disk,
        // which corresponds to offset 0 in our combined sb_buf (since we started reading at sector 2, offset 1024).
        let sb = unsafe { &*(sb_buf.as_ptr() as *const Superblock) };

        if sb.s_magic != EXT4_MAGIC {
            crate::serial::write_serial_str("EXT4 Superblock magic check FAILED! Got: ");
            crate::serial::write_hex(sb.s_magic as u64);
            crate::serial::write_serial_str("\n");
            panic!("Invalid EXT4 filesystem magic");
        }

        let block_size = 1024 << sb.s_log_block_size;
        let inodes_per_group = sb.s_inodes_per_group as usize;
        let blocks_per_group = sb.s_blocks_per_group as usize;
        let inode_size = sb.s_inode_size as usize;

        // Check descriptor size (offset 0xFE from start of superblock, which is byte 254)
        // If s_feature_incompat has 64bit flag (0x80), descriptor size is at offset 0xFE, else 32.
        let incompat_flags = u32::from_le_bytes([sb_buf[96], sb_buf[97], sb_buf[98], sb_buf[99]]);
        let desc_size = if (incompat_flags & 0x80) != 0 {
            u16::from_le_bytes([sb_buf[254], sb_buf[255]]) as usize
        } else {
            32
        };

        crate::serial::write_serial_str("EXT4 Filesystem detected:\n");
        crate::serial::write_serial_str("  Block Size:       ");
        crate::serial::write_hex(block_size as u64);
        crate::serial::write_serial_str("\n  Inodes Per Group: ");
        crate::serial::write_hex(inodes_per_group as u64);
        crate::serial::write_serial_str("\n  Inode Size:       ");
        crate::serial::write_hex(inode_size as u64);
        crate::serial::write_serial_str("\n  Descriptor Size:  ");
        crate::serial::write_hex(desc_size as u64);
        crate::serial::write_serial_str("\n");

        unsafe {
            EXT4_FS = Some(Ext4 {
                block_size,
                inodes_per_group,
                blocks_per_group,
                inode_size,
                desc_size,
            });
        }
    }

    // Read a block from disk into a vector
    pub fn read_block(&self, block_num: u32, buf: &mut [u8]) {
        let sectors_per_block = self.block_size / 512;
        let start_sector = block_num as usize * sectors_per_block;

        for i in 0..sectors_per_block {
            let mut sec_buf = [0u8; 512];
            ata_read_sector((start_sector + i) as u32, &mut sec_buf);
            let offset = i * 512;
            buf[offset..(offset + 512)].copy_from_slice(&sec_buf);
        }
    }

    // Read an inode by number
    pub fn read_inode(&self, inode_num: u32) -> Ext4Inode {
        let group = (inode_num - 1) / self.inodes_per_group as u32;
        let index = (inode_num - 1) % self.inodes_per_group as u32;

        // Group descriptor table starting block:
        // If block size is 1024, it's block 2, else block 1.
        let gd_block = if self.block_size == 1024 { 2 } else { 1 };

        // Read the GD block
        let mut gd_buf = alloc::vec![0u8; self.block_size];
        self.read_block(gd_block, &mut gd_buf);

        // Find the inode table starting block from group descriptor
        let gd_offset = group as usize * self.desc_size;
        let gd = unsafe { &*(gd_buf.as_ptr().add(gd_offset) as *const GroupDescriptor32) };
        let itable_start_block = gd.bg_inode_table_lo;

        // Read the inode block
        let inode_offset = index as usize * self.inode_size;
        let inode_block = itable_start_block + (inode_offset / self.block_size) as u32;
        let offset_in_block = inode_offset % self.block_size;

        let mut itable_buf = alloc::vec![0u8; self.block_size];
        self.read_block(inode_block, &mut itable_buf);

        let mut inode = Ext4Inode {
            i_mode: 0,
            i_uid: 0,
            i_size_lo: 0,
            i_atime: 0,
            i_ctime: 0,
            i_mtime: 0,
            i_dtime: 0,
            i_gid: 0,
            i_links_count: 0,
            i_blocks_lo: 0,
            i_flags: 0,
            i_osd1: 0,
            i_block: [0; 60],
            i_generation: 0,
            i_file_acl_lo: 0,
            i_size_high: 0,
            i_obso_faddr: 0,
            i_osd2: [0; 12],
        };

        unsafe {
            let src_ptr = itable_buf.as_ptr().add(offset_in_block);
            let dest_ptr = &mut inode as *mut Ext4Inode as *mut u8;
            crate::mem::memcpy(dest_ptr, src_ptr, core::mem::size_of::<Ext4Inode>());
        }

        inode
    }

    // Translate a logical file block index to a physical block number using the inode extent tree
    pub fn map_block(&self, inode: &Ext4Inode, logical_block: u32) -> Option<u32> {
        let eh = unsafe { &*(inode.i_block.as_ptr() as *const ExtentHeader) };

        if eh.eh_magic != EXT4_MIN_EH_MAGIC(EXT4_EXTENTS_MAGIC) {
            // Not using extents? (Could be old block pointer map, we don't support it for simplicity,
            // as modern ext4 always uses extents).
            crate::serial::write_serial_str("ERROR: Inode does not use extents!\n");
            return None;
        }

        self.search_extent_node(inode.i_block.as_ptr(), eh, logical_block)
    }

    fn search_extent_node(&self, node_ptr: *const u8, eh: &ExtentHeader, logical_block: u32) -> Option<u32> {
        let depth = eh.eh_depth;
        let entries = eh.eh_entries as usize;

        if depth == 0 {
            // Leaf node: array of Extents follows header
            let extents_ptr = unsafe { node_ptr.add(core::mem::size_of::<ExtentHeader>()) } as *const Extent;
            for i in 0..entries {
                let ext = unsafe { &*extents_ptr.add(i) };
                if logical_block >= ext.ee_block && logical_block < ext.ee_block + ext.ee_len as u32 {
                    let start_block = ((ext.ee_start_hi as u64) << 32) | ext.ee_start_lo as u64;
                    let offset = logical_block - ext.ee_block;
                    return Some((start_block + offset as u64) as u32);
                }
            }
            None
        } else {
            // Internal node: array of ExtentIdx follows header
            let indexes_ptr = unsafe { node_ptr.add(core::mem::size_of::<ExtentHeader>()) } as *const ExtentIdx;
            // Find the index block that covers logical_block
            let mut target_idx = 0;
            for i in 0..entries {
                let idx = unsafe { &*indexes_ptr.add(i) };
                if logical_block >= idx.ei_block {
                    target_idx = i;
                } else {
                    break;
                }
            }

            let idx = unsafe { &*indexes_ptr.add(target_idx) };
            let leaf_block = ((idx.ei_leaf_hi as u64) << 32) | idx.ei_leaf_lo as u64;

            // Read the internal node block from disk
            let mut node_buf = alloc::vec![0u8; self.block_size];
            self.read_block(leaf_block as u32, &mut node_buf);

            let sub_eh = unsafe { &*(node_buf.as_ptr() as *const ExtentHeader) };
            self.search_extent_node(node_buf.as_ptr(), sub_eh, logical_block)
        }
    }

    // Read file data into a vector
    pub fn read_file(&self, inode: &Ext4Inode) -> Vec<u8> {
        let size = ((inode.i_size_high as u64) << 32 | inode.i_size_lo as u64) as usize;
        let mut data = alloc::vec![0u8; size];

        let mut offset = 0;
        let mut logical_block = 0;

        while offset < size {
            let chunk_size = core::cmp::min(self.block_size, size - offset);
            if let Some(phys_block) = self.map_block(inode, logical_block) {
                let mut block_buf = alloc::vec![0u8; self.block_size];
                self.read_block(phys_block, &mut block_buf);
                data[offset..(offset + chunk_size)].copy_from_slice(&block_buf[0..chunk_size]);
            } else {
                // Sparse block / hole
                for i in 0..chunk_size {
                    data[offset + i] = 0;
                }
            }
            offset += self.block_size;
            logical_block += 1;
        }

        data
    }

    // List files in a directory inode, or find a file by name
    pub fn find_in_dir(&self, inode: &Ext4Inode, name: &str) -> Option<u32> {
        let dir_data = self.read_file(inode);
        let mut offset = 0;

        while offset < dir_data.len() {
            if offset + core::mem::size_of::<DirEntry>() > dir_data.len() {
                break;
            }

            let entry = unsafe { &*(dir_data.as_ptr().add(offset) as *const DirEntry) };
            if entry.rec_len == 0 {
                break;
            }

            if entry.inode != 0 && entry.name_len > 0 {
                let name_offset = offset + core::mem::size_of::<DirEntry>();
                if name_offset + entry.name_len as usize <= dir_data.len() {
                    let entry_name_bytes = &dir_data[name_offset..(name_offset + entry.name_len as usize)];
                    let entry_name = String::from_utf8_lossy(entry_name_bytes);
                    if entry_name == name {
                        return Some(entry.inode);
                    }
                }
            }
            offset += entry.rec_len as usize;
        }

        None
    }

    pub fn read_symlink(&self, inode: &Ext4Inode) -> String {
        let size = ((inode.i_size_high as u64) << 32 | inode.i_size_lo as u64) as usize;
        if size < 60 {
            // Fast symlink: target is stored in i_block
            let mut target = String::new();
            for i in 0..size {
                if inode.i_block[i] == 0 {
                    break;
                }
                target.push(inode.i_block[i] as char);
            }
            target
        } else {
            // Slow symlink: read target from blocks
            let data = self.read_file(inode);
            let mut target = String::new();
            for &byte in &data {
                if byte == 0 {
                    break;
                }
                target.push(byte as char);
            }
            target
        }
    }

    // Walk a path starting from root directory (Inode 2)
    pub fn lookup(&self, path: &str) -> Option<u32> {
        self.lookup_with_depth(path, 0)
    }

    fn lookup_with_depth(&self, path: &str, depth: usize) -> Option<u32> {
        if depth > 8 {
            return None;
        }

        let mut current_inode_num = 2; // Ext4 root inode is always 2
        let parts = path.split('/');

        for part in parts {
            if part.is_empty() {
                continue;
            }
            let inode = self.read_inode(current_inode_num);
            // Check if directory (mode bits 0xF000 must be 0x4000)
            if (inode.i_mode & 0xF000) != 0x4000 {
                return None; // Not a directory
            }

            if let Some(next_inode) = self.find_in_dir(&inode, part) {
                let next_inode_struct = self.read_inode(next_inode);
                if (next_inode_struct.i_mode & 0xF000) == 0xA000 {
                    // Symbolic link!
                    let target = self.read_symlink(&next_inode_struct);
                    if target.starts_with('/') {
                        if let Some(resolved) = self.lookup_with_depth(&target, depth + 1) {
                            current_inode_num = resolved;
                        } else {
                            return None;
                        }
                    } else {
                        if let Some(resolved) = self.lookup_relative(current_inode_num, &target, depth + 1) {
                            current_inode_num = resolved;
                        } else {
                            return None;
                        }
                    }
                } else {
                    current_inode_num = next_inode;
                }
            } else {
                return None; // File not found
            }
        }

        Some(current_inode_num)
    }

    fn lookup_relative(&self, base_inode_num: u32, path: &str, depth: usize) -> Option<u32> {
        if depth > 8 {
            return None;
        }

        let mut current_inode_num = base_inode_num;
        let parts = path.split('/');

        for part in parts {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                let inode = self.read_inode(current_inode_num);
                if (inode.i_mode & 0xF000) != 0x4000 {
                    return None;
                }
                if let Some(parent_inode) = self.find_in_dir(&inode, "..") {
                    current_inode_num = parent_inode;
                } else {
                    return None;
                }
                continue;
            }

            let inode = self.read_inode(current_inode_num);
            if (inode.i_mode & 0xF000) != 0x4000 {
                return None;
            }

            if let Some(next_inode) = self.find_in_dir(&inode, part) {
                let next_inode_struct = self.read_inode(next_inode);
                if (next_inode_struct.i_mode & 0xF000) == 0xA000 {
                    let target = self.read_symlink(&next_inode_struct);
                    if target.starts_with('/') {
                        if let Some(resolved) = self.lookup_with_depth(&target, depth + 1) {
                            current_inode_num = resolved;
                        } else {
                            return None;
                        }
                    } else {
                        if let Some(resolved) = self.lookup_relative(current_inode_num, &target, depth + 1) {
                            current_inode_num = resolved;
                        } else {
                            return None;
                        }
                    }
                } else {
                    current_inode_num = next_inode;
                }
            } else {
                return None;
            }
        }

        Some(current_inode_num)
    }

    pub fn get_dir_entries(&self, inode: &Ext4Inode) -> alloc::vec::Vec<(u32, alloc::string::String, u8)> {
        let dir_data = self.read_file(inode);
        let mut offset = 0;
        let mut entries = alloc::vec::Vec::new();

        while offset < dir_data.len() {
            if offset + core::mem::size_of::<DirEntry>() > dir_data.len() {
                break;
            }

            let entry = unsafe { &*(dir_data.as_ptr().add(offset) as *const DirEntry) };
            if entry.rec_len == 0 {
                break;
            }

            if entry.inode != 0 && entry.name_len > 0 {
                let name_offset = offset + core::mem::size_of::<DirEntry>();
                if name_offset + entry.name_len as usize <= dir_data.len() {
                    let entry_name_bytes = &dir_data[name_offset..(name_offset + entry.name_len as usize)];
                    let entry_name = alloc::string::String::from_utf8_lossy(entry_name_bytes).into_owned();
                    entries.push((entry.inode, entry_name, entry.file_type));
                }
            }
            offset += entry.rec_len as usize;
        }
        entries
    }
}

// Byte order helper since QEMU and ext4 are both little-endian,
// we just read values directly. But we use a compile-time helper to prevent structure endian issues.
#[inline(always)]
fn EXT4_MIN_EH_MAGIC(val: u16) -> u16 {
    val
}

pub fn get_fs() -> &'static Ext4 {
    unsafe { (*core::ptr::addr_of!(EXT4_FS)).as_ref().expect("EXT4 FS not initialized") }
}
