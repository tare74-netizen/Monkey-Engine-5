/* SPDX-License-Identifier: GPL-3.0-or-later
 * Host exercise of the fallback, forcing the target's observed ENOSYS.
 */
#define _GNU_SOURCE 1
#include <errno.h>
#include <time.h>
#include <stdio.h>
#include <stddef.h>

extern int __wrap_clock_nanosleep(clockid_t, int, const struct timespec *, struct timespec *);
static int native_result = ENOSYS;

int __real_clock_nanosleep(clockid_t clock, int flags,
                           const struct timespec *request, struct timespec *remaining)
{
    (void)clock; (void)flags; (void)request; (void)remaining;
    errno = EIO;
    return native_result;
}

static int before(struct timespec a, struct timespec b)
{
    return a.tv_sec < b.tv_sec || (a.tv_sec == b.tv_sec && a.tv_nsec < b.tv_nsec);
}

int main(void)
{
    struct timespec delay = {0, 10000000L};
    struct timespec start, end, deadline;
    if (clock_gettime(CLOCK_MONOTONIC, &start)) return 1;
    errno = EBUSY;
    if (__wrap_clock_nanosleep(CLOCK_MONOTONIC, 0, &delay, NULL) != 0 ||
        errno != EBUSY) return 2;
    if (clock_gettime(CLOCK_MONOTONIC, &end)) return 3;
    deadline = start;
    deadline.tv_nsec += delay.tv_nsec;
    if (deadline.tv_nsec >= 1000000000L) {
        deadline.tv_nsec -= 1000000000L; ++deadline.tv_sec;
    }
    if (before(end, deadline)) return 4;
    deadline = end;
    deadline.tv_nsec += delay.tv_nsec;
    if (deadline.tv_nsec >= 1000000000L) {
        deadline.tv_nsec -= 1000000000L; ++deadline.tv_sec;
    }
    if (__wrap_clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL) != 0)
        return 5;
    if (clock_gettime(CLOCK_MONOTONIC, &end) || before(end, deadline)) return 6;
    if (__wrap_clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &start, NULL) != 0)
        return 7;
    struct timespec bad = {0, 1000000000L};
    if (__wrap_clock_nanosleep(CLOCK_MONOTONIC, 0, &bad, NULL) != EINVAL ||
        __wrap_clock_nanosleep(CLOCK_MONOTONIC, 2, &delay, NULL) != EINVAL ||
        __wrap_clock_nanosleep(CLOCK_MONOTONIC, 0, NULL, NULL) != EINVAL)
        return 8;
    native_result = EINTR;
    errno = EBUSY;
    if (__wrap_clock_nanosleep(CLOCK_MONOTONIC, 0, &delay, NULL) != EINTR ||
        errno != EBUSY) return 9;
    puts("Host clock_nanosleep compatibility: PASS (ENOSYS fallback, deadlines, errors)");
    return 0;
}
