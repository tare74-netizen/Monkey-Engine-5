/* SPDX-License-Identifier: GPL-3.0-or-later
 * Native PS5 adapter for read-only application, installation and mount status.
 * Uses community SDK exports; target ABI compatibility requires validation.
 */
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/param.h>
#include <sys/mount.h>

extern int sceSystemServiceGetAppIdOfRunningBigApp(void);
/* ABI declaration cross-checked against SharpProspero SystemService.cs.
 * Query only; no permission or service initialization is forced. */
extern int sceSystemServiceGetAppTitleId(int app_id, unsigned char *title_id);
extern int sceAppInstUtilInitialize(void);
extern int sceAppInstUtilTerminate(void);
extern int sceAppInstUtilAppExists(const unsigned char *title_id, unsigned char *exists);
extern int sceAppInstUtilAppIsInInstalling(const unsigned char *title_id);
extern int sceAppInstUtilGetInstallProgress(const unsigned char *title_id, int *progress);

static int valid_title_id(const unsigned char *id)
{
    if (id[9] != 0) return 0;
    for (unsigned int i = 0; i < 9; ++i) {
        unsigned char c = id[i];
        if (!((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')))
            return 0;
    }
    return 1;
}

/* Keep the actual positive application ID as read-only evidence.
 * Missing foreground evidence cannot establish system-wide idle
 * (suspended apps, errors). Zero means unknown, not idle.
 * This numeric ID is not a title ID or an ownership credential. */
int monkey_ps5_foreground_app_id(void)
{
    int id = sceSystemServiceGetAppIdOfRunningBigApp();
    return id > 0 ? id : 0;
}

/* Positive foreground identity, with optional title information.
 * Return the app ID even when its title lookup is unavailable. Recheck
 * the foreground ID so that a changing app does not inherit stale metadata.
 */
int monkey_ps5_foreground_title(int app_id, unsigned char *title, unsigned int size)
{
    unsigned char local[16] = {0};
    if (app_id <= 0 || !title || size != 10) return -1;
    memset(title, 0, size);
    if (sceSystemServiceGetAppIdOfRunningBigApp() != app_id) return 0;
    if (sceSystemServiceGetAppTitleId(app_id, local) != 0 ||
        !valid_title_id(local)) return 0;
    if (sceSystemServiceGetAppIdOfRunningBigApp() != app_id) return 0;
    memcpy(title, local, size);
    return 1;
}

/* Observe one selected title, not a system-wide install inventory.
 * Return 2 for active install, 1 for installed and not reported installing,
 * 0 for absent and not reported installing, -1 for uncertainty. Raw
 * progress units are service-specific; -1 means unavailable.
 */
int monkey_ps5_install_evidence(const unsigned char *title, unsigned int size,
                                int *progress)
{
    if (!progress) return -1;
    *progress = -1;
    if (!title || size != 10 || !valid_title_id(title)) return -1;
    if (sceAppInstUtilInitialize() != 0) return -1;
    int state = -1;
    int active = sceAppInstUtilAppIsInInstalling(title);
    if (active > 0) {
        int value = -1;
        state = 2;
        if (sceAppInstUtilGetInstallProgress(title, &value) == 0 && value >= 0)
            *progress = value;
    } else if (active == 0) {
        unsigned char exists = 0xff;
        if (sceAppInstUtilAppExists(title, &exists) == 0 && exists <= 1) {
            active = sceAppInstUtilAppIsInInstalling(title);
            if (active == 0) state = exists == 1 ? 1 : 0;
            else if (active > 0) state = 2;
        }
    }
    if (sceAppInstUtilTerminate() != 0) state = -1;
    if (state != 2) *progress = -1;
    return state;
}

/* Exact mount evidence, including filesystem ID. Never authorize eject
 * from a slot number alone. An ID is valid only for this observation,
 * not a persistent device serial or a guarantee against replacement.
 */
int monkey_ps5_usb_mount_identity(unsigned int slot, unsigned char *id, unsigned int size,
                                 unsigned char *source, unsigned int capacity)
{
    char path[32];
    struct statfs info;
    if (slot > 7 || !id || size != 8 || sizeof(info.f_fsid) != 8 ||
        !source || capacity != 1024) return -1;
    memset(id, 0, size);
    memset(source, 0, capacity);
    int n = snprintf(path, sizeof(path), "/mnt/usb%u", slot);
    if (n < 0 || (size_t)n >= sizeof(path)) return -1;
    memset(&info, 0, sizeof(info));
    if (statfs(path, &info) != 0)
        return errno == ENOENT ? 0 : -1;
    const char *end = memchr(info.f_mntonname, '\0', sizeof(info.f_mntonname));
    if (!end) return -1;
    if (strcmp(info.f_mntonname, path) != 0) return 0;
    const char *src_end = memchr(info.f_mntfromname, '\0', sizeof(info.f_mntfromname));
    if (!src_end) return -1;
    size_t src_len = (size_t)(src_end - info.f_mntfromname);
    if (src_len == 0 || src_len >= capacity) return -1;
    memcpy(id, &info.f_fsid, size);
    memcpy(source, info.f_mntfromname, src_len);
    return 1;
}

/* Only report known filesystem families. Never export raw records, paths or
 * addresses. A missing query or a different record layout means unknown. */
extern int sysctlbyname(const char *, void *, size_t *, const void *, size_t)
    __attribute__((weak));
int monkey_ps5_vfs_families(void)
{
    struct xvfsconf rows[128];
    size_t bytes = sizeof(rows);
    if (!sysctlbyname || sysctlbyname("vfs.conflist", rows, &bytes, NULL, 0) != 0 ||
        !bytes || bytes > sizeof(rows) || bytes % sizeof(rows[0])) return -1;
    int mask = 0;
    for (size_t i = 0; i < bytes / sizeof(rows[0]); ++i) {
        const char *name = rows[i].vfc_name;
        if (!memchr(name, 0, sizeof(rows[i].vfc_name)) || !*name) return -1;
        if (!strcmp(name, "fusefs") || !strcmp(name, "fuse")) mask |= 1;
        if (!strcmp(name, "nfs") || !strcmp(name, "nfs4")) mask |= 2;
        if (!strcmp(name, "nullfs")) mask |= 4;
        if (!strcmp(name, "unionfs")) mask |= 8;
    }
    return mask;
}

/* Ordinary SDK nullfs operations, limited by the caller to a newly created
 * private directory. No overlay on system paths or replacement mounts. */
#include <sys/uio.h>
#define MM_FOLDER_FLAGS (MNT_RDONLY | MNT_NOSUID | MNT_NOEXEC)

int monkey_folder_identity(const char *source, const char *point, unsigned char *id)
{
    struct statfs s;
    if (!source || !point || !id || sizeof(s.f_fsid) != 8) return -EINVAL;
    if (statfs(point, &s)) return -errno;
    if (!memchr(s.f_mntonname, 0, sizeof(s.f_mntonname))) return -EIO;
    if (strcmp(s.f_mntonname, point)) return 0;
    if (!memchr(s.f_fstypename, 0, sizeof(s.f_fstypename)) ||
        !memchr(s.f_mntfromname, 0, sizeof(s.f_mntfromname)) ||
        strcmp(s.f_fstypename, "nullfs") || strcmp(s.f_mntfromname, source))
        return -EBUSY;
    memcpy(id, &s.f_fsid, 8);
    return (s.f_flags & MM_FOLDER_FLAGS) == MM_FOLDER_FLAGS ? 1 : 2;
}

int monkey_folder_mount(const char *source, const char *point)
{
    unsigned char id[8];
    if (monkey_folder_identity(source, point, id) != 0) return -EBUSY;
    if (strlen(source) >= sizeof(((struct statfs *)0)->f_mntfromname) ||
        strlen(point) >= sizeof(((struct statfs *)0)->f_mntonname)) return -ENAMETOOLONG;
    const char *args[] = {"fstype", "nullfs", "fspath", point, "target", source};
    struct iovec vec[6];
    for (unsigned i = 0; i < 6; ++i) {
        vec[i].iov_base = (void *)args[i];
        vec[i].iov_len = strlen(args[i]) + 1;
    }
    return nmount(vec, 6, MM_FOLDER_FLAGS) == 0 ? 0 : -errno;
}

int monkey_folder_unmount(const char *source, const char *point, const unsigned char *expected)
{
    unsigned char id[8];
    if (!expected || monkey_folder_identity(source, point, id) <= 0 ||
        memcmp(expected, id, sizeof(id))) return -EBUSY;
    return unmount(point, 0) == 0 ? 0 : -errno;
}
