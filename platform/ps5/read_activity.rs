// SPDX-License-Identifier: GPL-3.0-or-later
//! Physical block counters for a bounded operation on the current controller.
use monkey_engine_core::controller::Stats;
use serde_json::{json,Value};

#[derive(Default,Clone,Copy)]
pub(super) struct Activity{
    local:u64,lan:u64,ssd:u64,packed:u64,decoded:u64,
}
impl Activity{
    pub(super) fn between(a:Stats,b:Stats)->Self{
        Self{
            local:b.forge_local_reads.saturating_sub(a.forge_local_reads),
            lan:b.forge_lan_reads.saturating_sub(a.forge_lan_reads),
            ssd:b.forge_ssd_hits.saturating_sub(a.forge_ssd_hits),
            packed:b.packed_ram_hits.saturating_sub(a.packed_ram_hits),
            decoded:b.decoded_ram_hits.saturating_sub(a.decoded_ram_hits),
        }
    }
    pub(super) fn add(&mut self,delta:Self){
        self.local=self.local.saturating_add(delta.local);
        self.lan=self.lan.saturating_add(delta.lan);
        self.ssd=self.ssd.saturating_add(delta.ssd);
        self.packed=self.packed.saturating_add(delta.packed);
        self.decoded=self.decoded.saturating_add(delta.decoded);
    }
    pub(super) fn json(self)->Value{
        json!({"local_reads":self.local,"lan_reads":self.lan,"ssd_hits":self.ssd,
            "packed_ram_hits":self.packed,"decoded_ram_hits":self.decoded})
    }
}
