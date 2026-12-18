/* SPDX-License-Identifier: GPL-3.0-or-later
 * Real C-to-Rust ordinary archive delivery smoke test.
 * Only generated test data are used. No console integration or mutation.
 */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#include "application_abi.h"
#include <string.h>
#include <sys/stat.h>
#include <stddef.h>
#include <errno.h>

int32_t monkey_application_visit_probe(void *context, monkey_data_read_fn read_data)
{
    uint8_t output[64];
    memset(output,0x5a,sizeof(output));
    struct monkey_data_request req={MONKEY_DATA_ABI_VERSION,32,8};
    struct monkey_data_completion done=read_data(context,req,output,16);
    if (done.status!=MONKEY_DATA_BUFFER_TOO_SMALL||done.bytes!=0) return 50;
    req.version=0;
    done=read_data(context,req,output,sizeof(output));
    if (done.status!=MONKEY_DATA_INVALID_RECORD||done.bytes!=0) return 51;
    req.version=MONKEY_DATA_ABI_VERSION;
    req.offset=UINT64_MAX;
    done=read_data(context,req,output,sizeof(output));
    if (done.status!=MONKEY_DATA_INVALID_RANGE||done.bytes!=0) return 52;
    for (size_t i=0;i<sizeof(output);i++) if (output[i]!=0x5a) return 53;
    req.offset=8;
    done=read_data(context,req,output,sizeof(output));
    if (done.status!=MONKEY_DATA_OK||done.bytes!=32||done.ticket==0) return 54;
    uint64_t first=done.ticket;
    for (size_t i=0;i<32;i++) if (output[i]!=42) return 55;
    for (size_t i=32;i<sizeof(output);i++) if (output[i]!=0x5a) return 56;
    req.offset=8192-32;
    done=read_data(context,req,output,sizeof(output));
    if (done.status!=MONKEY_DATA_OK||done.bytes!=32||done.ticket<=first) return 57;
    for (size_t i=0;i<32;i++) if (output[i]!=42) return 58;
    return 0;
}

int32_t monkey_application_queue_probe(void *context, monkey_data_submit_fn submit,
    monkey_data_poll_fn poll, monkey_data_cancel_fn cancel)
{
    uint8_t output[64];
    memset(output,0x5a,sizeof(output));
    struct monkey_data_request req={MONKEY_DATA_ABI_VERSION,32,8};
    struct monkey_data_completion done=poll(context,NULL,0);
    if (done.status!=MONKEY_DATA_QUEUE_EMPTY || done.bytes!=0) return 71;
    req.version=0;
    struct monkey_data_submission rejected=submit(context,req);
    if (rejected.status!=MONKEY_DATA_INVALID_RECORD || rejected.ticket!=0 || rejected.reserved!=0) return 72;
    req.version=MONKEY_DATA_ABI_VERSION;
    struct monkey_data_submission first=submit(context,req);
    req.offset=8192-32;
    struct monkey_data_submission second=submit(context,req);
    req.offset=0;
    struct monkey_data_submission third=submit(context,req);
    if (first.status!=MONKEY_DATA_OK || second.status!=MONKEY_DATA_OK ||
        third.status!=MONKEY_DATA_OK || first.ticket==0 || second.ticket<=first.ticket ||
        third.ticket<=second.ticket || first.reserved || second.reserved || third.reserved) return 73;
    done=cancel(context,second.ticket);
    if (done.status!=MONKEY_DATA_CANCELLED || done.ticket!=second.ticket || done.bytes!=0) return 74;
    done=cancel(context,second.ticket);
    if (done.status!=MONKEY_DATA_UNKNOWN_TICKET || done.bytes!=0) return 75;
    done=poll(context,output,16);
    if (done.status!=MONKEY_DATA_BUFFER_TOO_SMALL || done.ticket!=first.ticket || done.bytes!=0) return 76;
    for (size_t i=0;i<sizeof(output);i++) if (output[i]!=0x5a) return 77;
    done=poll(context,output,sizeof(output));
    if (done.status!=MONKEY_DATA_OK || done.ticket!=first.ticket || done.bytes!=32) return 78;
    for (size_t i=0;i<32;i++) if (output[i]!=42) return 79;
    for (size_t i=32;i<sizeof(output);i++) if (output[i]!=0x5a) return 80;
    memset(output,0x5a,sizeof(output));
    done=poll(context,output,sizeof(output));
    if (done.status!=MONKEY_DATA_OK || done.ticket!=third.ticket || done.bytes!=32) return 81;
    for (size_t i=0;i<32;i++) if (output[i]!=42) return 82;
    for (size_t i=32;i<sizeof(output);i++) if (output[i]!=0x5a) return 83;
    done=poll(context,NULL,0);
    if (done.status!=MONKEY_DATA_QUEUE_EMPTY || done.bytes!=0) return 84;
    return 0;
}

/* Native SDK metadata reference. Only caller-owned test paths/descriptors.
 * Fixed-width output avoids sharing the platform-specific struct stat ABI. */
int32_t monkey_fixture_metadata(const char *path, int32_t fd, int32_t op,
    uint64_t out[7])
{
    struct stat value;
    memset(&value,0,sizeof(value));
    int rc;
    switch (op) {
    case 0: rc=lstat(path,&value); break;
    case 1: rc=stat(path,&value); break;
    case 2: rc=fstat(fd,&value); break;
    default: return EINVAL;
    }
    if (rc!=0) return errno ? errno : EIO;
    out[0]=(uint64_t)value.st_mode;
    out[1]=(uint64_t)value.st_size;
    out[2]=(uint64_t)value.st_nlink;
    out[3]=(uint64_t)sizeof(value);
    out[4]=(uint64_t)offsetof(struct stat,st_mode);
    out[5]=(uint64_t)offsetof(struct stat,st_size);
    out[6]=S_ISREG(value.st_mode)?1u:(S_ISDIR(value.st_mode)?2u:0u);
    return 0;
}
