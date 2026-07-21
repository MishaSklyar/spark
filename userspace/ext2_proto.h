/* Wire protocol between the kernel (src/fs_ipc.rs) and the userspace
 * ext2/3/4 translator (ext2_translator.c). Not part of any external
 * standard - this repository's own design, Hurd-translator-inspired.
 *
 * Request/reply are both flat byte blobs copied through the kernel's
 * fs_ipc scratch buffer (4096 bytes, src/fs_ipc.rs FS_SCRATCH_SIZE).
 * Fixed-size header + inline payload, no pointers (translator and caller
 * are different address spaces).
 */

#ifndef EXT2_PROTO_H
#define EXT2_PROTO_H

#define FS_OP_LOOKUP    1  /* path -> inode number + size + mode          */
#define FS_OP_READ      2  /* inode, offset, len -> data                  */
#define FS_OP_WRITE     3  /* inode, offset, len, data -> bytes written   */
#define FS_OP_READDIR   4  /* inode -> array of (ino, name, type)         */
#define FS_OP_GETATTR   5  /* inode -> size, mode, uid, gid, mtime        */
#define FS_OP_CREATE    6  /* path (data), mode (offset) -> new inode num */
#define FS_OP_TRUNCATE  7  /* inode, offset=new size -> status            */

#define FS_MAX_PATH    255
#define FS_MAX_DATA    (4096 - 64) /* leave room for header fields below */

struct fs_request {
    unsigned int op;          /* FS_OP_* */
    unsigned int inode;       /* target inode number (0 if using path) */
    unsigned long offset;     /* byte offset, for READ/WRITE */
    unsigned int len;         /* byte length, for READ/WRITE, or path length */
    char data[FS_MAX_DATA];   /* path (LOOKUP) or write payload (WRITE) */
};

struct fs_reply {
    int status;               /* 0 = ok, negative = -errno */
    unsigned int inode;       /* result inode number (LOOKUP) */
    unsigned long size;       /* file size (LOOKUP/GETATTR) */
    unsigned int mode;        /* linux-style mode bits (LOOKUP/GETATTR) */
    unsigned int len;         /* bytes valid in data[] (READ/READDIR) */
    char data[FS_MAX_DATA];   /* read payload or readdir entries */
};

#endif /* EXT2_PROTO_H */
