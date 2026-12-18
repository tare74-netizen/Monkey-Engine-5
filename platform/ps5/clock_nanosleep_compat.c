/* SPDX-License-Identifier: GPL-3.0-or-later
 * Adapted from the clock_nanosleep fallback in neokuze/ps5-rust,
 * crates/ps5-std-rt/src/lib.rs (blob bf68220764f5561443263590e69a7db2d8ac14bc).
 * https://github.com/neokuze/ps5-rust
 * Use SDK POSIX calls rather than raw syscalls. Only fall back on ENOSYS.
 */
#define _GNU_SOURCE 1
#include <errno.h>
#include <time.h>
#include <stddef.h>

extern int __real_clock_nanosleep(clockid_t, int, const struct timespec *, struct timespec *);

int __wrap_clock_nanosleep(clockid_t clock, int flags,
                           const struct timespec *request, struct timespec *remaining)
{
    const int saved = errno;
    int result = __real_clock_nanosleep(clock, flags, request, remaining);
    if (result != ENOSYS) {
        errno = saved;
        return result;
    }

    /* The fallback supports the ordinary Rust monotonic and realtime clocks.
     * Relative waits use the SDK nanosleep clock rate, not CPU-time clocks.
     */
    if ((clock != CLOCK_MONOTONIC && clock != CLOCK_REALTIME) ||
        (flags != 0 && flags != TIMER_ABSTIME) || request == NULL ||
        request->tv_sec < 0 || request->tv_nsec < 0 ||
        request->tv_nsec >= 1000000000L) {
        errno = saved;
        return EINVAL;
    }
    struct timespec delay = *request;
    if (flags == TIMER_ABSTIME) {
        struct timespec now;
        if (clock_gettime(clock, &now) != 0) {
            result = errno;
            errno = saved;
            return result;
        }
        if (delay.tv_sec < now.tv_sec ||
            (delay.tv_sec == now.tv_sec && delay.tv_nsec <= now.tv_nsec)) {
            errno = saved;
            return 0;
        }
        delay.tv_sec -= now.tv_sec;
        delay.tv_nsec -= now.tv_nsec;
        if (delay.tv_nsec < 0) {
            delay.tv_nsec += 1000000000L;
            --delay.tv_sec;
        }
        remaining = NULL;
    }
    /* clock_nanosleep returns a positive error number, unlike nanosleep.
     * Preserve EINTR and the remaining relative time for Rust's retry loop.
     * An absolute wait uses a snapshot of the requested clock; a concurrent
     * realtime clock adjustment is not an exact native absolute wait.
     */
    result = nanosleep(&delay, remaining) == 0 ? 0 : errno;
    errno = saved;
    return result;
}
