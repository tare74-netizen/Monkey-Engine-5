/* SPDX-License-Identifier: GPL-3.0-or-later
 * Adapter for OS-managed package installation, application launch and eject.
 * The platform determines request acceptance and authorization.
 */
#include <errno.h>
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>

extern int sceAppInstUtilInitialize(void);
extern int sceAppInstUtilTerminate(void);
extern int sceAppInstUtilAppExists(const unsigned char *, unsigned char *);
extern int sceAppInstUtilAppIsInInstalling(const unsigned char *);
extern int sceAppInstUtilAppInstallPkg(const char *, uint64_t);
extern int sceAppInstUtilAppInstallTitleDir(const unsigned char *, const char *, void *) __attribute__((weak));
extern int sceSystemServiceLaunchApp(const unsigned char *, const char *const *, const void *);

static int valid_title(const unsigned char *title, unsigned int size)
{
    if (!title || size != 10 || title[9] != 0) return 0;
    for (unsigned int i = 0; i < 9; ++i) {
        unsigned char c = title[i];
        if (!((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')))
            return 0;
    }
    return 1;
}

/* Return only request acceptance or an error. Never declare completion.
 * The caller owns the service lifecycle and must retain an installation
 * hold until it obtains authoritative terminal evidence.
 */
int monkey_ps5_request_standard_install(const char *path,
                                        const unsigned char *title,
                                        unsigned int size, int *attempted)
{
    if (!attempted) return -EINVAL;
    *attempted = 0;
    if (!path || path[0] != '/' || path[1] == 0 || !valid_title(title, size))
        return -EINVAL;
    int rc = sceAppInstUtilInitialize();
    if (rc != 0) return rc;
    unsigned char exists = 0xff;
    rc = sceAppInstUtilAppExists(title, &exists);
    if (rc == 0 && exists > 1) rc = -EIO;
    if (rc == 0 && exists == 1) rc = -EEXIST;
    if (rc == 0) {
        int active = sceAppInstUtilAppIsInInstalling(title);
        if (active < 0) rc = active;
        else if (active > 0) rc = -EBUSY;
    }
    if (rc == 0) {
        *attempted = 1;
        rc = sceAppInstUtilAppInstallPkg(path, UINT64_C(0));
    }
    int end = sceAppInstUtilTerminate();
    return rc != 0 ? rc : end;
}

/* Request launch of an installed title using default options.
 * Success may replace the caller.
 */
int monkey_ps5_request_standard_launch(const unsigned char *title,
                                       unsigned int size, int *attempted)
{
    if (!attempted) return -EINVAL;
    *attempted = 0;
    if (!valid_title(title, size)) return -EINVAL;
    int rc = sceAppInstUtilInitialize();
    if (rc != 0) return rc;
    unsigned char exists = 0xff;
    rc = sceAppInstUtilAppExists(title, &exists);
    if (rc == 0 && exists != 1) rc = exists == 0 ? -ENOENT : -EIO;
    if (rc == 0) {
        int active = sceAppInstUtilAppIsInInstalling(title);
        if (active < 0) rc = active;
        else if (active > 0) rc = -EBUSY;
    }
    int end = sceAppInstUtilTerminate();
    if (rc != 0 || end != 0) return rc != 0 ? rc : end;
    *attempted = 1;
    return sceSystemServiceLaunchApp(title, NULL, NULL);
}

/* Ordinary system eject, never forced unmount or direct automounter IPC.
 * The current identity is rechecked immediately before the OS call.
 * The OS controls permissions, busy-device handling and completion.
 */
extern int sceShellCoreUtilRequestEjectDevice(const char *path);
extern int monkey_ps5_usb_mount_identity(unsigned int, unsigned char *, unsigned int,
                                        unsigned char *, unsigned int);
int monkey_ps5_request_standard_eject(unsigned int slot, const unsigned char *id,
                                      const unsigned char *source, unsigned int length)
{
    unsigned char actual_id[8];
    unsigned char actual_source[1024];
    char path[32];
    if (slot > 7 || !id || !source || length == 0 || length >= sizeof(actual_source) ||
        memchr(source, 0, length)) return -EINVAL;
    int n = snprintf(path, sizeof(path), "/mnt/usb%u", slot);
    if (n < 0 || (size_t)n >= sizeof(path)) return -EINVAL;
    if (monkey_ps5_usb_mount_identity(slot, actual_id, sizeof(actual_id),
                                     actual_source, sizeof(actual_source)) != 1)
        return -ESTALE;
    if (memcmp(id, actual_id, sizeof(actual_id)) != 0 ||
        memcmp(source, actual_source, length) != 0 || actual_source[length] != 0)
        return -ESTALE;
    return sceShellCoreUtilRequestEjectDevice(path);
}

/* Register an extracted application directory. The caller has verified
 * parent/title against its local catalogue. No source relocation or removal.
 * A success requires both OS acceptance and an immediate presence check.
 * Positive one means accepted but still awaiting confirmation. */
int monkey_ps5_title_dir_available(void)
{
    return sceAppInstUtilAppInstallTitleDir != NULL;
}
int monkey_ps5_register_title_dir(const char *parent, const unsigned char *title,
                                  unsigned int size, int *attempted)
{
    if (!attempted) return -EINVAL;
    *attempted = 0;
    if (!monkey_ps5_title_dir_available()) return -ENOSYS;
    if (!valid_title(title, size) || !parent || parent[0] != '/') return -EINVAL;
    size_t n = strlen(parent);
    if (n < 2 || n >= 1024 || parent[n-1] != '/' || strstr(parent, "//") ||
        strstr(parent, "/../") || strstr(parent, "/./")) return -EINVAL;
    int rc = sceAppInstUtilInitialize();
    if (rc != 0) return rc;
    unsigned char exists = 0xff;
    rc = sceAppInstUtilAppExists(title, &exists);
    if (!rc && exists != 0) rc = exists == 1 ? -EEXIST : -EIO;
    if (!rc) {
        int active = sceAppInstUtilAppIsInInstalling(title);
        if (active) rc = active < 0 ? active : -EBUSY;
    }
    int pending = 0;
    if (!rc) {
        *attempted = 1;
        rc = sceAppInstUtilAppInstallTitleDir(title, parent, NULL);
        if (!rc) {
            exists = 0xff;
            pending = sceAppInstUtilAppExists(title, &exists) != 0 ||
                      exists != 1 || sceAppInstUtilAppIsInInstalling(title) != 0;
        }
    }
    int end = sceAppInstUtilTerminate();
    if (rc != 0) return rc > 0 ? -EIO : rc;
    if (end != 0) return end > 0 ? -EIO : end;
    return pending;
}
