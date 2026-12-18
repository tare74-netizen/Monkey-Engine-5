/* SPDX-License-Identifier: GPL-3.0-or-later */
#define _GNU_SOURCE 1
#include <sys/socket.h>
#include <netinet/in.h>
#include <fcntl.h>
#include <unistd.h>
#include <errno.h>
#include <stdio.h>

extern int monkey_accept4_compat(int, struct sockaddr *, socklen_t *, int);

int main(void)
{
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) return 1;
    struct sockaddr_in addr = {0};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) ||
        listen(listener, 4)) return 2;
    socklen_t len = sizeof(addr);
    if (getsockname(listener, (struct sockaddr *)&addr, &len)) return 3;
    if (monkey_accept4_compat(listener, NULL, NULL, 1) != -1 ||
        errno != EINVAL) return 4;
    if (monkey_accept4_compat(-1, NULL, NULL, 0) != -1 ||
        errno != EBADF) return 5;

    const int flags[] = {0, SOCK_CLOEXEC, SOCK_NONBLOCK, SOCK_CLOEXEC | SOCK_NONBLOCK};
    for (unsigned nonblocking = 0; nonblocking < 2; ++nonblocking) {
      int listener_flags = fcntl(listener, F_GETFL);
      if (listener_flags < 0 || fcntl(listener, F_SETFL,
            (listener_flags & ~O_NONBLOCK) | (nonblocking ? O_NONBLOCK : 0)) < 0) return 9;
      for (unsigned i = 0; i < sizeof(flags)/sizeof(flags[0]); ++i) {
        int client = socket(AF_INET, SOCK_STREAM, 0);
        if (client < 0 || connect(client, (struct sockaddr *)&addr, len)) return 6;
        int peer = monkey_accept4_compat(listener, NULL, NULL, flags[i]);
        if (peer < 0) return 7;
        int fdflags = fcntl(peer, F_GETFD);
        int status = fcntl(peer, F_GETFL);
        if (fdflags < 0 || status < 0 ||
            !!(fdflags & FD_CLOEXEC) != !!(flags[i] & SOCK_CLOEXEC) ||
            !!(status & O_NONBLOCK) != !!(flags[i] & SOCK_NONBLOCK)) return 8;
        close(peer);
        close(client);
      }
    }
    close(listener);
    puts("Host accept4 compatibility: PASS (eight flag/listener combinations and two errors)");
    return 0;
}
