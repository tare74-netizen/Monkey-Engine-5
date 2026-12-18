/* SPDX-License-Identifier: GPL-3.0-or-later
 * Filesystem subset of ps5-ai-cli platform/freebsd11.c (eb1d494),
 * as distributed by quer3q/ps5-dump-forge ps5/shim/freebsd11.c
 * (blob 06ef1e0b5efae73c0dda947222bb9b1c259133fc).
 * https://github.com/saawant12/ps5-ai-cli
 * https://github.com/quer3q/ps5-dump-forge
 * Adapted: the six upstream FreeBSD 11 symbol aliases are included;
 * SDK layout checks added. No replacement system libraries.
 */
#include <stddef.h>
#include <sys/stat.h>
#include <dirent.h>
#include <sys/event.h>
#include <time.h>

/* Values measured by the V5 native SDK fixture on the target. */
_Static_assert(sizeof(struct stat) == 120, "unexpected SDK stat size");
_Static_assert(offsetof(struct stat, st_mode) == 8, "unexpected SDK mode offset");
_Static_assert(offsetof(struct stat, st_size) == 72, "unexpected SDK size offset");

int ps5_freebsd11_stat(const char *path, struct stat *buffer) {
    return stat(path, buffer);
}
int ps5_freebsd11_fstat(int fd, struct stat *buffer) {
    return fstat(fd, buffer);
}
int ps5_freebsd11_lstat(const char *path, struct stat *buffer) {
    return lstat(path, buffer);
}
struct dirent *ps5_freebsd11_readdir(DIR *directory) {
    return readdir(directory);
}
__asm__(".symver ps5_freebsd11_stat,stat@FBSD_1.0");
__asm__(".symver ps5_freebsd11_fstat,fstat@FBSD_1.0");
__asm__(".symver ps5_freebsd11_lstat,lstat@FBSD_1.0");
__asm__(".symver ps5_freebsd11_readdir,readdir@FBSD_1.0");

int ps5_freebsd11_fstatat(int fd, const char *path, struct stat *buffer, int flags) {
    return fstatat(fd, path, buffer, flags);
}
int ps5_freebsd11_kevent(int fd, const struct kevent *changes, int nchanges,
                        struct kevent *events, int nevents,
                        const struct timespec *timeout) {
    return kevent(fd, changes, nchanges, events, nevents, timeout);
}
__asm__(".symver ps5_freebsd11_fstatat,fstatat@FBSD_1.1");
__asm__(".symver ps5_freebsd11_kevent,kevent@FBSD_1.0");
