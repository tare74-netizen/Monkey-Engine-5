/* SPDX-License-Identifier: GPL-3.0-or-later
 * Read-only PS5 process activity inventory. The RC8 kinfo_proc and AppInfo
 * layout is the existing device-specific reference; no other ABI is assumed.
 * Never modifies, signals, attaches to or launches another process.
 */
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <unistd.h>
#ifdef MONKEY_ACTIVITY_MOCK
extern int monkey_mock_sysctl(const int *, unsigned int, void *, size_t *, const void *, size_t);
#define sysctl monkey_mock_sysctl
#define CTL_KERN 1
#define KERN_PROC 14
#define KERN_PROC_PROC 8
#else
#include <sys/sysctl.h>
#endif

#define PID_OFFSET 72u
#define NAME_OFFSET 447u
#define MAX_INVENTORY (8u * 1024u * 1024u)
#define MAX_GAMES 256u

/* RC8 launch.rs AppInfo: app id, aligned opaque field, title and tail. */
struct app_info {
    uint32_t app_id;
    uint64_t opaque;
    unsigned char title[14];
    unsigned char tail[0x3c];
};
_Static_assert(offsetof(struct app_info, title) == 16, "PS5 app info layout");
_Static_assert(sizeof(struct app_info) == 96, "PS5 app info size");
extern int sceKernelGetAppInfo(pid_t, struct app_info *);

static int valid_title(const unsigned char *t)
{
    if (t[9] != 0) return 0;
    for (size_t i = 0; i < 4; ++i)
        if (t[i] < 'A' || t[i] > 'Z') return 0;
    for (size_t i = 4; i < 9; ++i)
        if (t[i] < '0' || t[i] > '9') return 0;
    return 1;
}
static int contains_pid(const int32_t *pids, unsigned int n, int32_t pid)
{
    for (unsigned int i = 0; i < n; ++i)
        if (pids[i] == pid) return 1;
    return 0;
}

/* Return 1: a current or still-visible previously identified game;
 * 0: a completely walked, visible inventory with system-app evidence and
 * no recognized/uncertain game; 2: incomplete classification; -1: failed
 * inventory. Non-app kernel/service processes need not have AppInfo.
 * For a game that temporarily loses metadata, retain its PID until it
 * disappears or a positive different non-game title is supplied.
 * All output is bounded and private to the application; no PID is sent
 * through the web API. A complete inventory is required even if a game
 * is found early.
 */
int monkey_ps5_game_inventory(const int32_t *previous, unsigned int previous_count,
                              int32_t *games, unsigned int capacity, unsigned int *found)
{
    if (!found) return -1;
    *found = 0;
    if (!games || capacity != MAX_GAMES || previous_count > MAX_GAMES ||
        (previous_count && !previous)) return -1;
    const int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_PROC, 0};
    size_t len = 0;
    if (sysctl(mib, 4, NULL, &len, NULL, 0) != 0 ||
        len < NAME_OFFSET + 1 || len > MAX_INVENTORY) return -1;
    size_t allocated = len + len / 4;
    if (allocated > MAX_INVENTORY) allocated = MAX_INVENTORY;
    unsigned char *buf = malloc(allocated);
    if (!buf) return -1;
    len = allocated;
    int result = -1;
    unsigned int count = 0;
    int own_visible = 0, system_visible = 0, uncertain = 0;
    if (sysctl(mib, 4, buf, &len, NULL, 0) != 0 || len > allocated) goto done;
    for (size_t off = 0; off < len;) {
        if (len - off < sizeof(int32_t)) goto done;
        int32_t size, pid;
        memcpy(&size, buf + off, sizeof(size));
        if (size <= (int32_t)NAME_OFFSET || (size_t)size > len - off) goto done;
        memcpy(&pid, buf + off + PID_OFFSET, sizeof(pid));
        const unsigned char *name = buf + off + NAME_OFFSET;
        size_t name_len = (size_t)size - NAME_OFFSET;
        const unsigned char *end = memchr(name, 0, name_len);
        if (!end || pid < 0) goto done;
        off += (size_t)size;
        if (pid == (int32_t)getpid()) own_visible = 1;
        if (pid == 0) continue;
        struct app_info info = {0};
        int rc = sceKernelGetAppInfo((pid_t)pid, &info);
        int valid = rc == 0 && valid_title(info.title);
        int game = valid && (!memcmp(info.title, "PPSA", 4) || !memcmp(info.title, "CUSA", 4));
        if (valid && !memcmp(info.title, "NPXS", 4)) system_visible = 1;
        if (!valid) {
            if (contains_pid(previous, previous_count, pid)) game = 1;
            else if ((rc == 0 && info.app_id != 0) ||
                     ((size_t)(end - name) >= 5 && !memcmp(name, "eboot", 5)))
                uncertain = 1;
        }
        if (game && !contains_pid(games, count, pid)) {
            if (count == capacity) goto done;
            games[count++] = pid;
        }
    }
    if (!own_visible) goto done;
    *found = count;
    result = count ? 1 : (uncertain || !system_visible ? 2 : 0);
done:
    free(buf);
    return result;
}
