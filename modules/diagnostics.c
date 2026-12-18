/* SPDX-License-Identifier: GPL-3.0-or-later
 * Host diagnostics plugin. No payload reads, threads, files or permanent log.
 * Fixed ABI shared with runtime_observation.rs. One serialized owner.
 */
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#define STAGES 9u
#define REPORTS 8u
#define BLOCKS 16u
#define NO_BLOCK UINT32_MAX
#define SLOW_US UINT64_C(25000)
struct observation {
    uint8_t revision[32]; uint64_t generation;
    uint32_t ordinal, stage; uint64_t bytes, elapsed_us;
};
struct totals { uint64_t samples, bytes, elapsed_us; };
struct slow_block { uint32_t ordinal, reserved; struct totals local, lan; };
struct report {
    uint8_t revision[32]; uint64_t generation;
    struct totals stages[STAGES];
    struct slow_block slow[BLOCKS]; uint64_t dropped_slow;
};
struct diagnostics { size_t count, next; struct report reports[REPORTS]; };
_Static_assert(sizeof(struct observation)==64,"observation ABI");
_Static_assert(sizeof(struct totals)==24,"totals ABI");
_Static_assert(sizeof(struct slow_block)==56,"slow block ABI");
_Static_assert(sizeof(struct report)==1160,"report ABI");
static uint64_t add(uint64_t a,uint64_t b) {
    return UINT64_MAX-a<b?UINT64_MAX:a+b;
}
static void record_total(struct totals *t,const struct observation *o) {
    t->samples=add(t->samples,1);t->bytes=add(t->bytes,o->bytes);
    t->elapsed_us=add(t->elapsed_us,o->elapsed_us);
}
uint32_t monkey_diag_abi(void) { return 1; }
void *monkey_diag_create(void) { return calloc(1,sizeof(struct diagnostics)); }
void monkey_diag_destroy(void *state) { free(state); }
size_t monkey_diag_bytes(void) { return sizeof(struct diagnostics); }
void monkey_diag_reset(void *state) { if(state) memset(state,0,sizeof(struct diagnostics)); }
void monkey_diag_record(void *state,const struct observation *o) {
    if(!state||!o||o->stage>=STAGES||o->generation==0)return;
    struct diagnostics *d=state;
    struct report *r=NULL;
    for(size_t i=0;i<d->count;i++) {
        struct report *candidate=&d->reports[i];
        if(candidate->generation==o->generation&&!memcmp(candidate->revision,o->revision,32)){
            r=candidate;break;
        }
    }
    if(!r){
        size_t slot=d->count<REPORTS?d->count++:d->next;
        d->next=(slot+1)%REPORTS;
        r=&d->reports[slot];memset(r,0,sizeof(*r));
        memcpy(r->revision,o->revision,32);r->generation=o->generation;
        for(size_t i=0;i<BLOCKS;i++)r->slow[i].ordinal=NO_BLOCK;
    }
    record_total(&r->stages[o->stage],o);
    if(o->stage>1||o->ordinal==NO_BLOCK||o->elapsed_us<SLOW_US)return;
    for(size_t i=0;i<BLOCKS;i++){
        struct slow_block *b=&r->slow[i];
        if(b->ordinal==o->ordinal||b->ordinal==NO_BLOCK){
            b->ordinal=o->ordinal;
            record_total(o->stage==0?&b->local:&b->lan,o);return;
        }
    }
    r->dropped_slow=add(r->dropped_slow,1);
}
size_t monkey_diag_reports(const void *state,struct report *out,size_t cap) {
    if(!state||!out)return 0;
    const struct diagnostics *d=state;
    size_t n=d->count<cap?d->count:cap;
    memcpy(out,d->reports,n*sizeof(*out));return n;
}
