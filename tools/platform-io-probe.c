/* SPDX-License-Identifier: GPL-3.0-or-later
 * Test-only platform integration of the existing collector with ordinary
 * POSIX socket I/O. No console services, persistent writes or deployment.
 */
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

/* Use the collector's actual ABI and implementation in this isolated test
 * translation unit; production dynamic module loading is not implied. */
#include "../modules/diagnostics.c"

static int check_io(void)
{
    int fd[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, fd) != 0) return 1;
    const char expected[] = "monkey";
    char received[sizeof(expected)] = {0};
    size_t written = 0, read_bytes = 0;
    int result = 0;
    while (written < sizeof(expected)) {
        ssize_t n = write(fd[0], expected + written, sizeof(expected) - written);
        if (n <= 0) { result = 2; break; }
        written += (size_t)n;
    }
    while (!result && read_bytes < sizeof(received)) {
        ssize_t n = read(fd[1], received + read_bytes, sizeof(received) - read_bytes);
        if (n <= 0) { result = 3; break; }
        read_bytes += (size_t)n;
    }
    if (!result && memcmp(expected, received, sizeof(expected))) result = 4;
    if (close(fd[0]) != 0 && !result) result = 5;
    if (close(fd[1]) != 0 && !result) result = 6;
    return result;
}

static int check_collector(void)
{
    if (monkey_diag_abi() != 1 || monkey_diag_bytes() == 0) return 10;
    void *state = monkey_diag_create();
    if (!state) return 11;
    struct observation o = {0};
    struct report r = {0};
    o.revision[0] = 1;
    o.generation = 1;
    o.ordinal = 2;
    o.stage = 0;
    o.bytes = 3;
    o.elapsed_us = 30000;
    monkey_diag_record(state, &o);
    int result = 0;
    if (monkey_diag_reports(state, &r, 1) != 1 ||
        r.generation != 1 || r.revision[0] != 1 ||
        r.stages[0].samples != 1 || r.stages[0].bytes != 3 ||
        r.slow[0].ordinal != 2 || r.slow[0].local.samples != 1) result = 12;
    monkey_diag_reset(state);
    if (monkey_diag_reports(state, &r, 1) != 0) result = 13;
    monkey_diag_destroy(state);
    return result;
}

int main(void)
{
    int result = check_io();
    if (!result) result = check_collector();
    if (result) {
        fprintf(stderr, "Platform IO/collector probe failed: %d\n", result);
        return 1;
    }
    puts("Platform IO/collector probe PASS");
    return 0;
}
