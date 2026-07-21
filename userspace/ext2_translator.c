/*
 * Userspace ext2/3/4 filesystem translator for the Spark toy kernel.
 *
 * Hurd-style: filesystem logic lives here, in a normal userspace process,
 * not linked into the kernel. The kernel (src/fs_ipc.rs, src/syscall.rs
 * syscalls 500-503) only provides a synchronous request/reply rendezvous
 * and raw disk sector access. See ext2_proto.h for the wire format.
 *
 * On-disk structure layouts (struct ext2fs, struct ext2fs_dinode,
 * struct ext2fs_direct_2, struct ext2_gd) are taken verbatim from
 * FreeBSD's sys/fs/ext2fs/ - see vendor/freebsd-ext2fs/include/ and the
 * "Third-party code" section of README.md. The disk I/O, extent-tree
 * walking, and directory-parsing *logic* below is this repository's own
 * code (originally written for src/ext4.rs, ported here), it does not
 * come from FreeBSD - only the struct layouts describing the on-disk
 * format do.
 *
 * Scope of this first pass: LOOKUP, READ (full), WRITE (in-place only -
 * overwrites bytes within already-allocated blocks/extents; cannot yet
 * grow a file or allocate new inodes - see TODO at ext2_write), READDIR,
 * GETATTR. Block/inode bitmap allocation for file growth and new file
 * creation is the next increment.
 */

#include <stdint.h>

/* The vendored FreeBSD headers assume BSD-flavor typedefs (ino_t, off_t,
 * daddr_t, doff_t) are already visible (normally via <sys/types.h> on a
 * real BSD kernel). musl provides ino_t/off_t but not the BSD-only
 * daddr_t/doff_t, so declare all four explicitly before including them -
 * matches the sizes FreeBSD itself uses (64-bit ino_t/off_t, 32-bit
 * daddr_t/doff_t) so struct layouts stay identical to upstream. */
typedef unsigned long ino_t;
typedef long off_t;
typedef int daddr_t;
typedef int32_t doff_t;

#include "../vendor/freebsd-ext2fs/include/fs.h"
#include "../vendor/freebsd-ext2fs/include/ext2fs.h"
#include "../vendor/freebsd-ext2fs/include/ext2_dinode.h"
#include "../vendor/freebsd-ext2fs/include/ext2_dir.h"
#include "ext2_proto.h"

/* ---- raw syscalls (same "syscall" ABI as userspace/init.c) ---- */

static long syscall2(long num, long a1, long a2) {
    long ret;
    __asm__ volatile(
        "mov %1, %%rax\n\t"
        "mov %2, %%rdi\n\t"
        "mov %3, %%rsi\n\t"
        "syscall\n\t"
        "mov %%rax, %0\n\t"
        : "=r"(ret)
        : "r"(num), "r"(a1), "r"(a2)
        : "rax", "rdi", "rsi", "rdx", "rcx", "r11", "memory"
    );
    return ret;
}

static long sys_write(int fd, const void *buf, unsigned long count) {
    long ret;
    __asm__ volatile(
        "mov $1, %%rax\n\t"
        "mov %1, %%rdi\n\t"
        "mov %2, %%rsi\n\t"
        "mov %3, %%rdx\n\t"
        "syscall\n\t"
        "mov %%rax, %0\n\t"
        : "=r"(ret)
        : "r"((long)fd), "r"(buf), "r"(count)
        : "rax", "rdi", "rsi", "rdx", "rcx", "r11", "memory"
    );
    return ret;
}

static void print(const char *s) {
    unsigned long len = 0;
    while (s[len]) len++;
    sys_write(1, s, len);
}

/* Kept for future debugging (this exact function found and pinned down
 * the pointer-arithmetic extent-corruption bug just above) - unused
 * once the bug it caught is fixed, hence the attribute. */
__attribute__((unused))
static void print_hex(unsigned long v) {
    char buf[19];
    buf[0] = '0'; buf[1] = 'x';
    for (int i = 0; i < 16; i++) {
        int nib = (int)((v >> ((15 - i) * 4)) & 0xF);
        buf[2 + i] = (char)(nib < 10 ? '0' + nib : 'a' + nib - 10);
    }
    buf[18] = '\n';
    sys_write(1, buf, 19);
}

/* Custom, non-Linux-ABI syscalls - see src/syscall.rs numbers 500-503. */
static long sys_fs_wait_request(void *buf, unsigned long len) { return syscall2(500, (long)buf, (long)len); }
static long sys_fs_reply(const void *buf, unsigned long len)  { return syscall2(501, (long)buf, (long)len); }
static long sys_disk_read(unsigned int lba, void *buf)        { return syscall2(502, (long)lba, (long)buf); }
static long sys_disk_write(unsigned int lba, const void *buf) { return syscall2(503, (long)lba, (long)buf); }

/* ---- minimal libc-free helpers ---- */

static void kmemcpy(void *dst, const void *src, unsigned long n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    while (n--) *d++ = *s++;
}

static void kmemset(void *dst, int c, unsigned long n) {
    unsigned char *d = (unsigned char *)dst;
    while (n--) *d++ = (unsigned char)c;
}

/* exact-length compare (both known length, no NUL needed) */
static int kstrcmp_n(const char *a, const char *b, unsigned int n) {
    unsigned int i;
    for (i = 0; i < n; i++) if (a[i] != b[i]) return 1;
    return 0;
}

/* ---- mounted filesystem state (single filesystem, single disk) ---- */

#define SECTOR_SIZE 512

static struct ext2fs g_sb;          /* raw on-disk superblock */
static unsigned int g_block_size;   /* bytes */
static unsigned int g_desc_size;    /* group descriptor size (32 or 64bit) */
static unsigned int g_inode_size;
static unsigned int g_inodes_per_group;
static unsigned int g_blocks_per_group;
static unsigned int g_gd_block;     /* first block of the group descriptor table */

static void read_block(unsigned int block_num, void *buf) {
    unsigned int sectors_per_block = g_block_size / SECTOR_SIZE;
    unsigned int start_sector = block_num * sectors_per_block;
    unsigned int i;
    for (i = 0; i < sectors_per_block; i++) {
        sys_disk_read(start_sector + i, (unsigned char *)buf + i * SECTOR_SIZE);
    }
}

static void write_block(unsigned int block_num, const void *buf) {
    unsigned int sectors_per_block = g_block_size / SECTOR_SIZE;
    unsigned int start_sector = block_num * sectors_per_block;
    unsigned int i;
    for (i = 0; i < sectors_per_block; i++) {
        sys_disk_write(start_sector + i, (const unsigned char *)buf + i * SECTOR_SIZE);
    }
}

static int mount(void) {
    unsigned char buf[1024];
    /* superblock lives at byte offset 1024 = sectors 2,3 (512B sectors) */
    sys_disk_read(2, buf);
    sys_disk_read(3, buf + 512);
    kmemcpy(&g_sb, buf, sizeof(g_sb));

    if (g_sb.e2fs_magic != E2FS_MAGIC) {
        print("ext2_translator: bad superblock magic\n");
        return -1;
    }

    g_block_size = 1024u << g_sb.e2fs_log_bsize;
    g_inodes_per_group = g_sb.e2fs_ipg;
    g_blocks_per_group = g_sb.e2fs_bpg;
    g_inode_size = g_sb.e2fs_inode_size ? g_sb.e2fs_inode_size : 128;
    g_gd_block = (g_block_size == 1024) ? 2 : 1;

    unsigned int incompat = g_sb.e2fs_features_incompat;
    g_desc_size = (incompat & EXT2F_INCOMPAT_64BIT) ? 64 : 32;

    return 0;
}

static void write_superblock(void) {
    unsigned char buf[1024];
    kmemcpy(buf, &g_sb, sizeof(g_sb));
    sys_disk_write(2, buf);
    sys_disk_write(3, buf + 512);
}

/* Group descriptor: only the fields we need (inode table start block).
 * Matches struct ext2_gd's leading layout for the 32bit case; for 64bit
 * descriptors g_desc_size skips the trailing high-bits fields we ignore. */
struct gd32 {
    uint32_t bg_block_bitmap;
    uint32_t bg_inode_bitmap;
    uint32_t bg_inode_table;
    uint16_t bg_free_blocks_count;
    uint16_t bg_free_inodes_count;
    uint16_t bg_used_dirs_count;
    uint16_t bg_flags;
    uint32_t bg_exclude_bitmap;
    uint16_t bg_block_bitmap_csum;
    uint16_t bg_inode_bitmap_csum;
    uint16_t bg_itable_unused;
    uint16_t bg_checksum;
};

static unsigned int inode_table_block_for_group(unsigned int group) {
    unsigned char gdbuf[4096];
    read_block(g_gd_block, gdbuf);
    struct gd32 *gd = (struct gd32 *)(gdbuf + group * g_desc_size);
    return gd->bg_inode_table;
}

static void read_dinode(unsigned int inum, struct ext2fs_dinode *out) {
    unsigned int group = (inum - 1) / g_inodes_per_group;
    unsigned int index = (inum - 1) % g_inodes_per_group;
    unsigned int itable_start = inode_table_block_for_group(group);

    unsigned int inode_offset = index * g_inode_size;
    unsigned int inode_block = itable_start + inode_offset / g_block_size;
    unsigned int offset_in_block = inode_offset % g_block_size;

    unsigned char blk[4096];
    read_block(inode_block, blk);
    kmemset(out, 0, sizeof(*out));
    kmemcpy(out, blk + offset_in_block, sizeof(struct ext2fs_dinode));
}

static void write_dinode(unsigned int inum, const struct ext2fs_dinode *in) {
    unsigned int group = (inum - 1) / g_inodes_per_group;
    unsigned int index = (inum - 1) % g_inodes_per_group;
    unsigned int itable_start = inode_table_block_for_group(group);

    unsigned int inode_offset = index * g_inode_size;
    unsigned int inode_block = itable_start + inode_offset / g_block_size;
    unsigned int offset_in_block = inode_offset % g_block_size;

    unsigned char blk[4096];
    read_block(inode_block, blk);
    kmemcpy(blk + offset_in_block, in, sizeof(struct ext2fs_dinode));
    write_block(inode_block, blk);
}

/* ---- block / inode bitmap allocation ----
 * Real ext2/3/4 allocation: scan each block group's bitmap for a free
 * bit, claim it, update the group descriptor's free count and the
 * superblock's global free count. No goal-block heuristics, orlov
 * allocator, or preallocation like real ext4 has - just first-fit - but
 * the on-disk bitmap/descriptor/superblock bookkeeping is done for real,
 * so e2fsck run against disk.img afterward would see a consistent fs. */

static unsigned int group_count(void) {
    return (g_sb.e2fs_bcount + g_blocks_per_group - 1) / g_blocks_per_group;
}

static int alloc_block(unsigned int *out_block) {
    unsigned char gdbuf[4096];
    read_block(g_gd_block, gdbuf);
    unsigned int ngroups = group_count();

    for (unsigned int grp = 0; grp < ngroups; grp++) {
        struct gd32 *gd = (struct gd32 *)(gdbuf + grp * g_desc_size);
        if (gd->bg_free_blocks_count == 0) continue;

        unsigned char bitmap[4096];
        read_block(gd->bg_block_bitmap, bitmap);
        for (unsigned int byte = 0; byte < g_block_size; byte++) {
            if (bitmap[byte] == 0xFF) continue;
            for (int bit = 0; bit < 8; bit++) {
                if (bitmap[byte] & (1 << bit)) continue;

                bitmap[byte] |= (unsigned char)(1 << bit);
                write_block(gd->bg_block_bitmap, bitmap);

                gd->bg_free_blocks_count--;
                write_block(g_gd_block, gdbuf);

                g_sb.e2fs_fbcount--;
                write_superblock();

                unsigned int blk_in_group = byte * 8 + (unsigned int)bit;
                *out_block = g_sb.e2fs_first_dblock + grp * g_blocks_per_group + blk_in_group;
                return 0;
            }
        }
    }
    return -1; /* -ENOSPC: filesystem full */
}

static int alloc_inode(unsigned int *out_inum) {
    unsigned char gdbuf[4096];
    read_block(g_gd_block, gdbuf);
    unsigned int ngroups = group_count();

    for (unsigned int grp = 0; grp < ngroups; grp++) {
        struct gd32 *gd = (struct gd32 *)(gdbuf + grp * g_desc_size);
        if (gd->bg_free_inodes_count == 0) continue;

        unsigned char bitmap[4096];
        read_block(gd->bg_inode_bitmap, bitmap);
        for (unsigned int byte = 0; byte < (g_inodes_per_group + 7) / 8; byte++) {
            if (bitmap[byte] == 0xFF) continue;
            for (int bit = 0; bit < 8; bit++) {
                unsigned int idx_in_group = byte * 8 + (unsigned int)bit;
                if (idx_in_group >= g_inodes_per_group) break;
                if (bitmap[byte] & (1 << bit)) continue;

                bitmap[byte] |= (unsigned char)(1 << bit);
                write_block(gd->bg_inode_bitmap, bitmap);

                gd->bg_free_inodes_count--;
                write_block(g_gd_block, gdbuf);

                g_sb.e2fs_ficount--;
                write_superblock();

                *out_inum = grp * g_inodes_per_group + idx_in_group + 1;
                return 0;
            }
        }
    }
    return -1; /* -ENOSPC */
}

/* ---- extent tree walk (ext4 EXT4_EXTENTS inodes only - this disk image
 * is always extent-based, see AGENTS.md fix history) ---- */

struct ext4_extent_header {
    uint16_t eh_magic;
    uint16_t eh_entries;
    uint16_t eh_max;
    uint16_t eh_depth;
    uint32_t eh_generation;
};
struct ext4_extent {
    uint32_t ee_block;
    uint16_t ee_len;
    uint16_t ee_start_hi;
    uint32_t ee_start_lo;
};
struct ext4_extent_idx {
    uint32_t ei_block;
    uint32_t ei_leaf_lo;
    uint16_t ei_leaf_hi;
    uint16_t ei_unused;
};
#define EXT4_EXT_MAGIC 0xF30A

static int map_block_node(const unsigned char *node, unsigned int logical, unsigned int *phys_out) {
    const struct ext4_extent_header *eh = (const struct ext4_extent_header *)node;
    unsigned int entries = eh->eh_entries;
    unsigned int i;

    if (eh->eh_depth == 0) {
        const struct ext4_extent *ext = (const struct ext4_extent *)(node + sizeof(*eh));
        for (i = 0; i < entries; i++) {
            if (logical >= ext[i].ee_block && logical < ext[i].ee_block + ext[i].ee_len) {
                unsigned long start = ((unsigned long)ext[i].ee_start_hi << 32) | ext[i].ee_start_lo;
                *phys_out = (unsigned int)(start + (logical - ext[i].ee_block));
                return 0;
            }
        }
        return -1;
    } else {
        const struct ext4_extent_idx *idx = (const struct ext4_extent_idx *)(node + sizeof(*eh));
        unsigned int target = 0;
        for (i = 0; i < entries; i++) {
            if (logical >= idx[i].ei_block) target = i; else break;
        }
        unsigned long leaf = ((unsigned long)idx[target].ei_leaf_hi << 32) | idx[target].ei_leaf_lo;
        unsigned char child[4096];
        read_block((unsigned int)leaf, child);
        return map_block_node(child, logical, phys_out);
    }
}

/* Returns 0 and *phys_out set on success, -1 if the inode isn't
 * extent-based or the block is a hole. */
static int map_block(const struct ext2fs_dinode *inode, unsigned int logical, unsigned int *phys_out) {
    const struct ext4_extent_header *eh = (const struct ext4_extent_header *)inode->e2di_blocks;
    if (eh->eh_magic != EXT4_EXT_MAGIC) return -1;
    return map_block_node((const unsigned char *)inode->e2di_blocks, logical, phys_out);
}

static unsigned long dinode_size(const struct ext2fs_dinode *inode) {
    return ((unsigned long)inode->e2di_size_high << 32) | inode->e2di_size;
}

static void set_dinode_size(struct ext2fs_dinode *inode, unsigned long size) {
    inode->e2di_size = (uint32_t)size;
    inode->e2di_size_high = (uint32_t)(size >> 32);
}

/* Append one physical block at logical position `logical` to inode's
 * extent tree. Inline-only (eh_depth == 0, up to eh_max extents stored
 * directly in the 60-byte e2di_blocks union) - real ext4 spills to an
 * indirect tree (allocating a separate extent-index block) once an inode
 * needs more than ~4 non-contiguous extents. That spill isn't
 * implemented here: once eh_entries reaches eh_max with no room to
 * extend the last extent contiguously, this returns -1 and the caller
 * (ext2_write) reports -ENOSPC even though the real filesystem has free
 * space. Files built from few large contiguous writes (the common case -
 * apk extracting a file in one go, echo/cat appending) stay well under
 * this limit; heavily fragmented growth patterns will hit it. Flagged as
 * a known gap rather than silently miscounted. */
static int inode_append_block(struct ext2fs_dinode *inode, unsigned int new_block, unsigned int logical) {
    struct ext4_extent_header *eh = (struct ext4_extent_header *)inode->e2di_blocks;
    if (eh->eh_magic != EXT4_EXT_MAGIC) {
        eh->eh_magic = EXT4_EXT_MAGIC;
        eh->eh_entries = 0;
        eh->eh_max = 4; /* (60 - sizeof(header)) / sizeof(extent) = 40/12 = 3.33 -> 4 fits w/ header 12B + 4*12B = 60B exactly */
        eh->eh_depth = 0;
        eh->eh_generation = 0;
    }
    if (eh->eh_depth != 0) return -1; /* indirect trees not supported for growth */

    /* Byte-cast before adding sizeof(*eh) - e2di_blocks is uint32_t[],
     * so plain pointer arithmetic on it scales by sizeof(uint32_t) (4),
     * not bytes; "+ sizeof(*eh)" (12) would actually skip 48 bytes,
     * landing the extent array 36 bytes past where map_block/ext2_read
     * expect it. Found via a read-after-write verification trace: the
     * header (magic/entries) round-tripped fine (written via a straight
     * pointer cast, no arithmetic), but the extent entries themselves
     * always read back as zero from the correct offset - because they'd
     * actually been written 48 bytes further into e2di_blocks instead. */
    struct ext4_extent *ext = (struct ext4_extent *)((unsigned char *)inode->e2di_blocks + sizeof(*eh));
    if (eh->eh_entries > 0) {
        struct ext4_extent *last = &ext[eh->eh_entries - 1];
        unsigned long last_start = ((unsigned long)last->ee_start_hi << 32) | last->ee_start_lo;
        if (last->ee_block + last->ee_len == logical &&
            last_start + last->ee_len == new_block &&
            last->ee_len < 32768) {
            last->ee_len++;
            return 0;
        }
    }
    if (eh->eh_entries >= eh->eh_max) return -1; /* -ENOSPC (extent tree full) */

    struct ext4_extent *e = &ext[eh->eh_entries];
    e->ee_block = logical;
    e->ee_len = 1;
    e->ee_start_hi = 0; /* block numbers here always fit in 32 bits */
    e->ee_start_lo = new_block;
    eh->eh_entries++;
    return 0;
}

/* ---- read / write file data ---- */

static unsigned long ext2_read(unsigned int inum, unsigned long offset, unsigned int len, unsigned char *out) {
    struct ext2fs_dinode inode;
    read_dinode(inum, &inode);
    unsigned long size = dinode_size(&inode);
    if (offset >= size) return 0;
    if (offset + len > size) len = (unsigned int)(size - offset);

    unsigned long done = 0;
    unsigned char blk[4096];
    while (done < len) {
        unsigned int logical = (unsigned int)((offset + done) / g_block_size);
        unsigned int off_in_block = (unsigned int)((offset + done) % g_block_size);
        unsigned int chunk = g_block_size - off_in_block;
        if (chunk > len - done) chunk = (unsigned int)(len - done);

        unsigned int phys;
        if (map_block(&inode, logical, &phys) == 0) {
            read_block(phys, blk);
            kmemcpy(out + done, blk + off_in_block, chunk);
        } else {
            kmemset(out + done, 0, chunk); /* sparse hole */
        }
        done += chunk;
    }
    return done;
}

/* Writes into existing allocated blocks in place; once past the current
 * end of the extent tree, allocates new blocks (alloc_block) and appends
 * them to the inode's extent tree (inode_append_block, inline-extents
 * only - see its comment for the fragmentation-limit caveat), growing
 * the file. Updates and persists the inode (size + extent tree) at the
 * end. Returns bytes actually written - can be less than requested if
 * the extent tree fills up (see inode_append_block) or the disk fills
 * up (alloc_block); callers must handle a short write (src/vfs.rs does -
 * returns -ENOSPC to the caller when zero progress was made at all). */
static unsigned long ext2_write(unsigned int inum, unsigned long offset, unsigned int len, const unsigned char *in) {
    struct ext2fs_dinode inode;
    read_dinode(inum, &inode);
    unsigned long size = dinode_size(&inode);

    unsigned long done = 0;
    unsigned char blk[4096];
    int dirty = 0;
    while (done < len) {
        unsigned int logical = (unsigned int)((offset + done) / g_block_size);
        unsigned int off_in_block = (unsigned int)((offset + done) % g_block_size);
        unsigned int chunk = g_block_size - off_in_block;
        if (chunk > len - done) chunk = (unsigned int)(len - done);

        unsigned int phys;
        if (map_block(&inode, logical, &phys) == 0) {
            read_block(phys, blk);
        } else {
            /* Hole or past current EOF: allocate a fresh block for it.
             * (Doesn't distinguish "hole in the middle" from "growth at
             * the end" - both just get a newly allocated, zeroed block,
             * which is correct either way.) */
            if (alloc_block(&phys) != 0) break; /* -ENOSPC: disk full */
            if (inode_append_block(&inode, phys, logical) != 0) break; /* extent tree full */
            kmemset(blk, 0, g_block_size);
            dirty = 1;
        }
        kmemcpy(blk + off_in_block, in + done, chunk);
        write_block(phys, blk);
        done += chunk;

        if (offset + done > size) {
            size = offset + done;
            dirty = 1;
        }
    }

    if (dirty) {
        set_dinode_size(&inode, size);
        write_dinode(inum, &inode);
    }
    return done;
}

/* ---- directory lookup ---- */

static int find_in_dir(unsigned int dir_inum, const char *name, unsigned int namelen, unsigned int *out_inum) {
    struct ext2fs_dinode dir;
    read_dinode(dir_inum, &dir);
    unsigned long size = dinode_size(&dir);

    unsigned char *dirbuf = 0;
    static unsigned char dirbuf_storage[65536]; /* generous static scratch */
    if (size > sizeof(dirbuf_storage)) size = sizeof(dirbuf_storage);
    dirbuf = dirbuf_storage;
    ext2_read(dir_inum, 0, (unsigned int)size, dirbuf);

    unsigned long off = 0;
    while (off < size) {
        struct ext2fs_direct_2 *e = (struct ext2fs_direct_2 *)(dirbuf + off);
        if (e->e2d_reclen == 0) break;
        if (e->e2d_ino != 0 && e->e2d_namlen == namelen) {
            if (!kstrcmp_n(e->e2d_name, name, namelen)) {
                *out_inum = e->e2d_ino;
                return 0;
            }
        }
        off += e->e2d_reclen;
    }
    return -1;
}

/* Insert a (name -> inum) directory entry into dir_inum's directory data,
 * splitting an existing record's slack space if one has enough room
 * (the standard ext2 technique - most directory blocks have slack since
 * rec_len is rounded up and reused-after-delete records keep their
 * original span), or appending a brand new block to the directory if
 * none do. Returns 0 on success, -1 on failure (disk/extent-tree full). */
static int insert_dir_entry(unsigned int dir_inum, const char *name, unsigned int namelen, unsigned int inum, unsigned char file_type) {
    struct ext2fs_dinode dir;
    read_dinode(dir_inum, &dir);
    unsigned long size = dinode_size(&dir);
    unsigned int needed = EXT2_DIR_REC_LEN(namelen);
    unsigned int nblocks = (unsigned int)(size / g_block_size);

    unsigned char blk[4096];
    for (unsigned int logical = 0; logical < nblocks; logical++) {
        unsigned int phys;
        if (map_block(&dir, logical, &phys) != 0) continue;
        read_block(phys, blk);

        unsigned int off = 0;
        while (off < g_block_size) {
            struct ext2fs_direct_2 *e = (struct ext2fs_direct_2 *)(blk + off);
            if (e->e2d_reclen == 0) break;
            unsigned int used = (e->e2d_ino != 0) ? EXT2_DIR_REC_LEN(e->e2d_namlen) : 0;
            unsigned int slack = e->e2d_reclen - used;

            if (slack >= needed) {
                if (used > 0) {
                    /* Split: shrink the existing record, place the new
                     * one right after it. */
                    unsigned int old_reclen = e->e2d_reclen;
                    e->e2d_reclen = (uint16_t)used;
                    struct ext2fs_direct_2 *ne = (struct ext2fs_direct_2 *)(blk + off + used);
                    ne->e2d_ino = inum;
                    ne->e2d_reclen = (uint16_t)(old_reclen - used);
                    ne->e2d_namlen = (uint8_t)namelen;
                    ne->e2d_type = file_type;
                    kmemcpy(ne->e2d_name, name, namelen);
                } else {
                    /* Reused empty slot - keep its reclen (preserves the
                     * chain to the next record), just fill it in. */
                    e->e2d_ino = inum;
                    e->e2d_namlen = (uint8_t)namelen;
                    e->e2d_type = file_type;
                    kmemcpy(e->e2d_name, name, namelen);
                }
                write_block(phys, blk);
                return 0;
            }
            off += e->e2d_reclen;
        }
    }

    /* No slack anywhere - grow the directory by one block. */
    unsigned int new_phys;
    if (alloc_block(&new_phys) != 0) return -1;
    if (inode_append_block(&dir, new_phys, nblocks) != 0) return -1;

    kmemset(blk, 0, g_block_size);
    struct ext2fs_direct_2 *e = (struct ext2fs_direct_2 *)blk;
    e->e2d_ino = inum;
    e->e2d_reclen = (uint16_t)g_block_size;
    e->e2d_namlen = (uint8_t)namelen;
    e->e2d_type = file_type;
    kmemcpy(e->e2d_name, name, namelen);
    write_block(new_phys, blk);

    set_dinode_size(&dir, size + g_block_size);
    write_dinode(dir_inum, &dir);
    return 0;
}

#define EXT2_S_IFMT  0xF000
#define EXT2_S_IFLNK 0xA000

/* Fast symlink (target < 60 bytes): stored inline in e2di_blocks (same
 * 60-byte union used for the extent tree on regular files). Slow symlink
 * (target >= 60 bytes): stored as normal file data, read via ext2_read -
 * this only works if the symlink's target ever needed extents, which at
 * <4KB never does in practice, so a plain data-block read is fine here
 * without going through map_block's extent-only assumption (a slow
 * symlink's inode also doesn't have the extents flag set, unlike regular
 * files on this filesystem - it uses old-style direct block pointers,
 * which ext2_read/map_block don't handle. Slow symlinks are rare enough
 * in practice - Alpine's /bin, /lib/ld-musl symlinks are all short
 * enough to be fast symlinks - that this gap is left as a known TODO
 * rather than blocking the common case). */
static unsigned int read_symlink_target(unsigned int inum, char *out, unsigned int outcap) {
    struct ext2fs_dinode inode;
    read_dinode(inum, &inode);
    unsigned long size = dinode_size(&inode);
    if (size >= 60) return 0; /* slow symlink - not supported yet */
    unsigned int n = (unsigned int)size;
    if (n > outcap) n = outcap;
    kmemcpy(out, inode.e2di_blocks, n);
    return n;
}

static int lookup_path_depth(const char *path, unsigned int pathlen, unsigned int start_inum, int depth, unsigned int *out_inum) {
    if (depth > 8) return -1;
    unsigned int cur = start_inum;
    unsigned int i = 0;
    while (i < pathlen) {
        while (i < pathlen && path[i] == '/') i++;
        unsigned int start = i;
        while (i < pathlen && path[i] != '/') i++;
        unsigned int seglen = i - start;
        if (seglen == 0) continue;
        unsigned int next;
        if (find_in_dir(cur, path + start, seglen, &next) != 0) return -1;

        /* Resolve symlinks immediately, before descending further - a
         * symlinked directory component needs to be followed too, not
         * just a symlinked final component (e.g. /bin/ls -> busybox). */
        struct ext2fs_dinode next_inode;
        read_dinode(next, &next_inode);
        if ((next_inode.e2di_mode & EXT2_S_IFMT) == EXT2_S_IFLNK) {
            char target[256];
            unsigned int tlen = read_symlink_target(next, target, sizeof(target));
            if (tlen == 0) return -1; /* unsupported slow symlink */
            unsigned int resolved;
            if (target[0] == '/') {
                if (lookup_path_depth(target, tlen, EXT2_ROOTINO, depth + 1, &resolved) != 0) return -1;
            } else {
                if (lookup_path_depth(target, tlen, cur, depth + 1, &resolved) != 0) return -1;
            }
            next = resolved;
        }
        cur = next;
    }
    *out_inum = cur;
    return 0;
}

static int lookup_path(const char *path, unsigned int pathlen, unsigned int *out_inum) {
    return lookup_path_depth(path, pathlen, EXT2_ROOTINO, 0, out_inum);
}

/* ---- file/dir creation ---- */

/* Splits "path" into parent-dir path [0, split) and final-component name
 * [split, pathlen), skipping a run of trailing '/' before the split. */
static void split_parent(const char *path, unsigned int pathlen, unsigned int *parent_len, unsigned int *name_start, unsigned int *name_len) {
    unsigned int end = pathlen;
    while (end > 0 && path[end - 1] == '/') end--; /* trim trailing slashes */
    unsigned int i = end;
    while (i > 0 && path[i - 1] != '/') i--;
    *name_start = i;
    *name_len = end - i;
    *parent_len = (i > 0) ? i - 1 : 0; /* drop the separating '/' itself; 0 -> root */
}

/* Creates a new regular file at `path` with `mode`. Allocates an inode
 * (extent tree left empty - lazily initialized by the first ext2_write,
 * see inode_append_block), inserts its directory entry into the parent.
 * Returns 0 and *out_inum set on success. */
static int create_file(const char *path, unsigned int pathlen, unsigned int mode, unsigned int *out_inum) {
    unsigned int parent_len, name_start, name_len;
    split_parent(path, pathlen, &parent_len, &name_start, &name_len);
    if (name_len == 0 || name_len > EXT2FS_MAXNAMLEN) return -1;

    unsigned int parent_inum;
    if (parent_len == 0) {
        parent_inum = EXT2_ROOTINO;
    } else if (lookup_path(path, parent_len, &parent_inum) != 0) {
        return -1; /* parent directory doesn't exist */
    }

    unsigned int existing;
    if (find_in_dir(parent_inum, path + name_start, name_len, &existing) == 0) {
        *out_inum = existing; /* already exists - O_CREAT is a no-op on an existing file */
        return 0;
    }

    unsigned int new_inum;
    if (alloc_inode(&new_inum) != 0) return -1; /* -ENOSPC */

    struct ext2fs_dinode inode;
    kmemset(&inode, 0, sizeof(inode));
    inode.e2di_mode = (uint16_t)mode;
    inode.e2di_nlink = 1;
    /* e2di_blocks left zeroed - inode_append_block lazily sets up the
     * extent header on the first real write. */
    write_dinode(new_inum, &inode);

    if (insert_dir_entry(parent_inum, path + name_start, name_len, new_inum, EXT2_FT_REG_FILE) != 0) {
        return -1;
    }

    *out_inum = new_inum;
    return 0;
}

/* Sets an inode's reported size directly. Used for O_TRUNC. Does NOT
 * free the blocks the file used to occupy (a real truncate would run
 * them back through the block bitmap as freed) - they're just orphaned,
 * unreachable via the now-reset extent tree, silently wasting space
 * until e2fsck (or a real implementation of this) reclaims them. Known
 * gap, flagged rather than silently incorrect-but-unremarked. */
static int truncate_file(unsigned int inum, unsigned long new_size) {
    struct ext2fs_dinode inode;
    read_dinode(inum, &inode);
    set_dinode_size(&inode, new_size);
    if (new_size == 0) {
        /* Reset the extent tree too, so the next write starts a fresh
         * inline extent list instead of trying to append onto (and
         * misinterpreting) the abandoned one. */
        kmemset(inode.e2di_blocks, 0, sizeof(inode.e2di_blocks));
    }
    write_dinode(inum, &inode);
    return 0;
}

/* ---- protocol dispatch ---- */

static struct fs_request req;
static struct fs_reply rep;

static void handle_request(unsigned long reqlen) {
    (void)reqlen;
    kmemset(&rep, 0, sizeof(rep));

    switch (req.op) {
    case FS_OP_LOOKUP: {
        unsigned int inum;
        if (lookup_path(req.data, req.len, &inum) != 0) {
            rep.status = -2; /* -ENOENT */
            break;
        }
        struct ext2fs_dinode inode;
        read_dinode(inum, &inode);
        rep.status = 0;
        rep.inode = inum;
        rep.size = dinode_size(&inode);
        rep.mode = inode.e2di_mode;
        break;
    }
    case FS_OP_GETATTR: {
        struct ext2fs_dinode inode;
        read_dinode(req.inode, &inode);
        rep.status = 0;
        rep.inode = req.inode;
        rep.size = dinode_size(&inode);
        rep.mode = inode.e2di_mode;
        break;
    }
    case FS_OP_READ: {
        unsigned int n = req.len;
        if (n > FS_MAX_DATA) n = FS_MAX_DATA;
        unsigned long got = ext2_read(req.inode, req.offset, n, (unsigned char *)rep.data);
        rep.status = 0;
        rep.len = (unsigned int)got;
        break;
    }
    case FS_OP_WRITE: {
        unsigned int n = req.len;
        if (n > FS_MAX_DATA) n = FS_MAX_DATA;
        unsigned long put = ext2_write(req.inode, req.offset, n, (const unsigned char *)req.data);
        rep.status = 0;
        rep.len = (unsigned int)put;
        break;
    }
    case FS_OP_READDIR: {
        struct ext2fs_dinode dir;
        read_dinode(req.inode, &dir);
        unsigned long size = dinode_size(&dir);
        unsigned int n = (unsigned int)size;
        if (n > FS_MAX_DATA) n = FS_MAX_DATA;
        unsigned long got = ext2_read(req.inode, 0, n, (unsigned char *)rep.data);
        rep.status = 0;
        rep.len = (unsigned int)got; /* raw ext2fs_direct_2 records, caller parses */
        break;
    }
    case FS_OP_CREATE: {
        unsigned int inum;
        unsigned int mode = (unsigned int)req.offset; /* mode passed in offset field */
        if (create_file(req.data, req.len, mode, &inum) != 0) {
            rep.status = -28; /* -ENOSPC (or bad parent path) */
            break;
        }
        rep.status = 0;
        rep.inode = inum;
        break;
    }
    case FS_OP_TRUNCATE: {
        truncate_file(req.inode, req.offset);
        rep.status = 0;
        break;
    }
    default:
        rep.status = -38; /* -ENOSYS */
        break;
    }

    sys_fs_reply(&rep, sizeof(rep));
}

void _start(void) {
    print("ext2_translator: mounting...\n");
    if (mount() != 0) {
        print("ext2_translator: mount failed, exiting\n");
        __asm__ volatile("mov $60, %%rax\n\tmov $1, %%rdi\n\tsyscall" : : : "rax", "rdi");
    }
    print("ext2_translator: mounted, serving requests\n");

    for (;;) {
        long n = sys_fs_wait_request(&req, sizeof(req));
        if (n <= 0) continue;
        handle_request((unsigned long)n);
    }
}
