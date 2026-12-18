/* SPDX-License-Identifier: GPL-3.0-or-later
 * Monkey-owned ordinary data protocol. Not a Sony AMPR interface.
 * Caller owns output storage. No native game or system integration.
 */
#ifndef MONKEY_APPLICATION_ABI_H
#define MONKEY_APPLICATION_ABI_H
#include <stdint.h>
#include <stddef.h>
#define MONKEY_DATA_ABI_VERSION 1u
#define MONKEY_DATA_MAX_READ (1024u * 1024u)
enum monkey_data_status {
    MONKEY_DATA_OK=0, MONKEY_DATA_INVALID_RANGE=1, MONKEY_DATA_BUSY=2,
    MONKEY_DATA_STALE_SELECTION=3, MONKEY_DATA_READ_FAILED=4,
    MONKEY_DATA_CANCELLED=5, MONKEY_DATA_TICKET_EXHAUSTED=6,
    MONKEY_DATA_INVALID_RECORD=7, MONKEY_DATA_BUFFER_TOO_SMALL=8,
    MONKEY_DATA_QUEUE_EMPTY=9, MONKEY_DATA_UNKNOWN_TICKET=10
};
struct monkey_data_request {
    uint32_t version;
    uint32_t length;
    uint64_t offset;
};
struct monkey_data_completion {
    uint64_t ticket;
    uint32_t status;
    uint32_t bytes;
};
_Static_assert(sizeof(struct monkey_data_request)==16,"request ABI size");
_Static_assert(offsetof(struct monkey_data_request,offset)==8,"request ABI offset");
_Static_assert(sizeof(struct monkey_data_completion)==16,"completion ABI size");
_Static_assert(offsetof(struct monkey_data_completion,status)==8,"completion ABI status");
/* A reader and context are borrowed only during a synchronous visitor.
 * Do not retain either, call concurrently, reenter the owner, or pass
 * buffers overlapping the context. Output must already be initialized.
 * A failed delivery leaves the requested buffer untouched.
 */
typedef struct monkey_data_completion (*monkey_data_read_fn)(
    void *context, struct monkey_data_request request, uint8_t *output, uint32_t capacity);
typedef int32_t (*monkey_data_visit_fn)(void *context, monkey_data_read_fn reader);
/* Accepted submissions are not completions. All tickets and callbacks
 * expire at visitor return. Poll services at most one queued read and may
 * block. A short buffer does not consume the request.
 */
struct monkey_data_submission {
    uint64_t ticket;
    uint32_t status;
    uint32_t reserved;
};
_Static_assert(sizeof(struct monkey_data_submission)==16,"submission ABI size");
_Static_assert(offsetof(struct monkey_data_submission,status)==8,"submission ABI status");
typedef struct monkey_data_submission (*monkey_data_submit_fn)(
    void *context, struct monkey_data_request request);
typedef struct monkey_data_completion (*monkey_data_poll_fn)(
    void *context, uint8_t *output, uint32_t capacity);
typedef struct monkey_data_completion (*monkey_data_cancel_fn)(
    void *context, uint64_t ticket);
typedef int32_t (*monkey_data_queue_visit_fn)(void *context,
    monkey_data_submit_fn submit, monkey_data_poll_fn poll, monkey_data_cancel_fn cancel);
#endif
