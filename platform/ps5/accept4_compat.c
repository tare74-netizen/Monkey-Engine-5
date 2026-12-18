/* SPDX-License-Identifier: GPL-3.0-or-later
 * Local accept4 fallback for the diagnostic process on older SDKs.
 * accept + fcntl is not atomic with fork/exec. This fallback is for a
 * process that does not create child processes or exec concurrently.
 */
#define _GNU_SOURCE 1
#include <sys/socket.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>

#ifndef MONKEY_ACCEPT4_NAME
#define MONKEY_ACCEPT4_NAME accept4
#endif

int MONKEY_ACCEPT4_NAME(int listener, struct sockaddr *address,
                       socklen_t *length, int flags)
{
    if (flags & ~(SOCK_CLOEXEC | SOCK_NONBLOCK)) {
        errno = EINVAL;
        return -1;
    }
    int fd = accept(listener, address, length);
    if (fd < 0)
        return -1;

    /* A BSD accept() may inherit O_NONBLOCK from the listening socket.
     * accept4 must instead establish the requested state, including clearing
     * an inherited bit when the corresponding flag is absent. */
    int fdflags = fcntl(fd, F_GETFD);
    if (fdflags < 0)
        goto fail;
    int requested_fdflags = (fdflags & ~FD_CLOEXEC) |
                            ((flags & SOCK_CLOEXEC) ? FD_CLOEXEC : 0);
    if (requested_fdflags != fdflags &&
        fcntl(fd, F_SETFD, requested_fdflags) < 0)
        goto fail;
    int status = fcntl(fd, F_GETFL);
    if (status < 0)
        goto fail;
    int requested_status = (status & ~O_NONBLOCK) |
                           ((flags & SOCK_NONBLOCK) ? O_NONBLOCK : 0);
    if (requested_status != status &&
        fcntl(fd, F_SETFL, requested_status) < 0)
        goto fail;
    return fd;

fail: {
        int saved = errno;
        (void)close(fd);
        errno = saved;
        return -1;
    }
}
