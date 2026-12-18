/* SPDX-License-Identifier: GPL-3.0-or-later */
#include "monkey_vfs.h"
#include <assert.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>
#include <pthread.h>

struct task {
    mmv_session *session;
    uint64_t file;
    unsigned char first;
};
static void *read_first(void *arg) {
    struct task *task = arg;
    for (int i = 0; i < 16; ++i) {
        unsigned char byte = 255;
        assert(mmv_pread(task->session, task->file, 0, &byte, 1) == 1);
        assert(byte == task->first);
    }
    return NULL;
}
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    assert(argc == 2 || argc == 3);
    uint64_t generation = strtoull(argv[1], NULL, 10);
    mmv_session *s;
    if (argc == 3) {
        s = mmv_connect(argv[2], generation, "PPSA12345");
    } else {
        assert(!mmv_connect_fd(0, generation + 1, "PPSA12345"));
        assert(!mmv_connect_fd(0, generation, "PPSA54321"));
        s = mmv_connect_fd(0, generation, "PPSA12345");
    }
    assert(s);
    mmv_entry stat, page[MMV_PAGE];
    assert(mmv_stat(s, "", &stat) == 0 && stat.directory);
    assert(mmv_list(s, "", NULL, page) == MMV_PAGE);
    assert(!strcmp(page[0].name, "a") && page[0].directory);
    char after[1024];
    strcpy(after, page[MMV_PAGE-1].name);
    assert(mmv_list(s, "", after, page) > 0 && strcmp(page[0].name, after) > 0);
    uint64_t packed, loose;
    assert(mmv_open(s, "../other", &packed) < 0);
    assert(mmv_open(s, "a", &packed) == MMV_DIRECTORY);
    assert(mmv_open(s, "a/b.bin", &packed) == 0);
    assert(mmv_open(s, "eboot.bin", &loose) == 0 && packed != loose);
    /* Outlive the owner's normal ten-second peer timeout. */
    sleep(12);
    struct task a = {s, packed, 0}, b = {s, loose, 's'};
    pthread_t left, right;
    assert(pthread_create(&left, NULL, read_first, &a) == 0);
    assert(pthread_create(&right, NULL, read_first, &b) == 0);
    assert(pthread_join(left, NULL) == 0);
    assert(pthread_join(right, NULL) == 0);
    unsigned char buf[32] = {0};
    const uint64_t block = 262144;
    assert(mmv_pread(s, packed, block-2, buf, 4) == 4);
    assert(buf[0] == (block-2)%251 && buf[1] == (block-1)%251 && buf[2] == 9 && buf[3] == 9);
    assert(mmv_pread(s, loose, 10, buf, sizeof buf) == 12 && !memcmp(buf, "fixture only", 12));
    assert(mmv_pread(s, packed, block+4999, buf, sizeof buf) == 1 && buf[0] == 9);
    assert(mmv_pread(s, packed, UINT64_MAX, buf, 1) == 0);
    assert(mmv_close(s, packed) == 0);
    assert(mmv_pread(s, packed, 0, buf, 4) == MMV_INVALID && buf[0] == 9);
    assert(mmv_pread(s, loose, 0, buf, 9) == 9 && !memcmp(buf, "synthetic", 9));
    if (argc == 2) {
        assert(shutdown(0, SHUT_RDWR) == 0);
        assert(mmv_pread(s, loose, 0, buf, 8) == MMV_DISCONNECTED);
        assert(!memcmp(buf, "synthetic", 9));
        assert(mmv_pread(s, loose, 1, buf, 8) == MMV_DISCONNECTED);
    }
    assert(mmv_close(s, loose) == 0);
    mmv_disconnect(s);
    puts("Native C reader over Monkey VFS: PASS");
    return 0;
}
