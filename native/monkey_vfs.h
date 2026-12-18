/* SPDX-License-Identifier: GPL-3.0-or-later */
#ifndef MONKEY_VFS_H
#define MONKEY_VFS_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

typedef struct mmv_session mmv_session;
typedef struct {
    uint64_t bytes;
    uint32_t directory;
    char name[1024];
} mmv_entry;
enum { MMV_PAGE = 32, MMV_MAX_READ = 1048576, MMV_MAX_FILES = 256 };
enum { MMV_INVALID = -1, MMV_MISSING = -2, MMV_DISCONNECTED = -3,
       MMV_DIRECTORY = -4, MMV_IO = -5, MMV_FULL = -6 };

/* All strings are NUL-terminated UTF-8. Use relative paths or "" for root.
   Connect returns NULL on failure. The FD variant duplicates a connected
   Unix stream, sharing socket options. Do not use the original for I/O.
   Connections verify title metadata and a bounded boot sample, then run
   a periodic root stat until disconnect. Disconnect shuts down the socket
   including any duplicates. Close the original descriptor after handoff. */
mmv_session *mmv_connect(const char *socket_path, uint64_t generation, const char *title_id);
/* Select the current generation for this exact title on the same socket.
   Returns NULL on mismatch. Use mmv_connect when a specific generation is required. */
mmv_session *mmv_connect_active(const char *socket_path, const char *title_id);
mmv_session *mmv_connect_fd(int32_t fd, uint64_t generation, const char *title_id);

/* Use only live sessions. Calls serialize internally. Supply writable,
   aligned, non-overlapping output storage for the entire call.
   Stat, open and close return 0 on success. All errors are negative. */
int32_t mmv_stat(const mmv_session *, const char *path, mmv_entry *out);
/* Returns 0..32 entries. Start with NULL, then pass the last name.
   The output array must have room for MMV_PAGE entries. */
int32_t mmv_list(const mmv_session *, const char *path, const char *after, mmv_entry out[MMV_PAGE]);
int32_t mmv_open(const mmv_session *, const char *path, uint64_t *handle);
/* Returns bytes read, 0 at EOF. Output capacity must be at least len. */
int32_t mmv_pread(const mmv_session *, uint64_t handle, uint64_t offset, void *out, size_t len);
int32_t mmv_close(const mmv_session *, uint64_t handle);
/* Call once, after all threads have stopped using this session. */
void mmv_disconnect(mmv_session *);
#ifdef __cplusplus
}
#endif
#endif
