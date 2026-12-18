/* SPDX-License-Identifier: GPL-3.0-or-later
 * One foreground, owner-only, read-only mount per Monkey VFS connection. */
#define FUSE_USE_VERSION 31
#define _FILE_OFFSET_BITS 64
#include <fuse.h>
#include "monkey_vfs.h"
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static mmv_session *reader;
static int status(int r) {
    switch (r) {
    case MMV_INVALID: return -EINVAL;
    case MMV_MISSING: return -ENOENT;
    case MMV_DIRECTORY: return -EISDIR;
    case MMV_FULL: return -EMFILE;
    case MMV_DISCONNECTED: return -ENOTCONN;
    default: return r < 0 ? -EIO : r;
    }
}

static int attributes(const char *path, struct stat *st, struct fuse_file_info *fi) {
    (void)fi;
    mmv_entry row;
    int r = mmv_stat(reader, path+1, &row);
    if (r < 0) return status(r);
    if (row.bytes > INT64_MAX) return -EOVERFLOW;
    memset(st, 0, sizeof(*st));
    st->st_uid = getuid();
    st->st_gid = getgid();
    st->st_mode = row.directory ? S_IFDIR | 0500 : S_IFREG | 0400;
    st->st_nlink = row.directory ? 2 : 1;
    st->st_size = row.directory ? 0 : (off_t)row.bytes;
    return 0;
}

/* Stable ordinal cookies over the generation's immutable directory order.
 * Replaying earlier pages on seek keeps directory memory bounded. */
static int listing(const char *path, void *out, fuse_fill_dir_t fill, off_t off,
                   struct fuse_file_info *fi, enum fuse_readdir_flags flags) {
    (void)fi;
    (void)flags;
    if (off < 0) return -EINVAL;
    if (off < 1 && fill(out, ".", NULL, 1, 0)) return 0;
    if (off < 2 && fill(out, "..", NULL, 2, 0)) return 0;
    mmv_entry page[MMV_PAGE];
    char after[sizeof(page[0].name)] = {0};
    off_t pos = 2;
    for (;;) {
        int n = mmv_list(reader, path+1, *after ? after : NULL, page);
        if (n <= 0) return status(n);
        for (int i = 0; i < n; ++i) {
            const char *name = page[i].name;
            if (strcmp(name, after) <= 0 || strchr(name, '/') ||
                !strcmp(name, ".") || !strcmp(name, "..")) return -EIO;
            if (++pos > off && fill(out, name, NULL, pos, 0)) return 0;
            strcpy(after, name);
        }
    }
}

static int open_file(const char *path, struct fuse_file_info *fi) {
    if ((fi->flags & O_ACCMODE) != O_RDONLY || (fi->flags & (O_TRUNC|O_APPEND)))
        return -EROFS;
    uint64_t handle;
    int r = mmv_open(reader, path+1, &handle);
    if (r < 0) return status(r);
    fi->fh = handle;
    fi->direct_io = 1;
    return 0;
}

static int read_file(const char *path, char *out, size_t len, off_t off,
                     struct fuse_file_info *fi) {
    (void)path;
    if (off < 0 || len > INT_MAX) return -EINVAL;
    size_t done = 0;
    while (done < len) {
        size_t chunk = len-done > MMV_MAX_READ ? MMV_MAX_READ : len-done;
        int n = mmv_pread(reader, fi->fh, (uint64_t)off+done, out+done, chunk);
        if (n < 0) return status(n);
        done += (size_t)n;
        if ((size_t)n < chunk) break;
    }
    return (int)done;
}

static int release_file(const char *path, struct fuse_file_info *fi) {
    (void)path;
    return status(mmv_close(reader, fi->fh));
}

static int empty_private_dir(const char *path) {
    struct stat st;
    if (path[0] != '/' || lstat(path, &st) || !S_ISDIR(st.st_mode) ||
        st.st_uid != getuid() || (st.st_mode & 0777) != 0700) return 0;
    DIR *dir = opendir(path);
    if (!dir) return 0;
    errno = 0;
    struct dirent *e;
    while ((e = readdir(dir))) {
        if (strcmp(e->d_name, ".") && strcmp(e->d_name, "..")) break;
    }
    int ok = !e && !errno;
    closedir(dir);
    return ok;
}

int main(int argc, char **argv) {
    if (argc != 5 || !empty_private_dir(argv[4]) ||
        !*argv[2] || strspn(argv[2], "0123456789") != strlen(argv[2])) {
        fprintf(stderr, "Usage: %s SOCKET GENERATION TITLE_ID /absolute/empty-private-dir\n", argv[0]);
        return 2;
    }
    errno = 0;
    unsigned long long generation = strtoull(argv[2], NULL, 10);
    if (errno || !generation) return 2;
    reader = mmv_connect(argv[1], generation, argv[3]);
    if (!reader) {
        fputs("Unable to verify the selected reader\n", stderr);
        return 1;
    }
    const struct fuse_operations ops = {
        .getattr = attributes, .readdir = listing, .open = open_file,
        .read = read_file, .release = release_file
    };
    char *args[] = {argv[0], "-f", "-s", "-o",
        "ro,nosuid,nodev,noexec,default_permissions,attr_timeout=0,entry_timeout=0",
        argv[4], NULL};
    int r = fuse_main(6, args, &ops, NULL);
    mmv_disconnect(reader);
    return r;
}
