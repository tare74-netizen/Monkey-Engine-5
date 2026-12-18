/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Link-only consumer. Hold references to every entry point without opening
 * sockets or running a title. Keep this object out of the management ELF. */
#include "monkey_vfs.h"
#include <stddef.h>

_Static_assert(sizeof(mmv_entry) == 1040, "mmv_entry size");
_Static_assert(offsetof(mmv_entry, name) == 12, "mmv_entry layout");

#define KEEP(name) static __typeof__(&name) volatile ref_##name = &name
KEEP(mmv_connect);
KEEP(mmv_connect_active);
KEEP(mmv_connect_fd);
KEEP(mmv_stat);
KEEP(mmv_list);
KEEP(mmv_open);
KEEP(mmv_pread);
KEEP(mmv_close);
KEEP(mmv_disconnect);

int main(void) {
    return !(ref_mmv_connect && ref_mmv_connect_active && ref_mmv_connect_fd && ref_mmv_stat &&
             ref_mmv_list && ref_mmv_open && ref_mmv_pread &&
             ref_mmv_close && ref_mmv_disconnect);
}
