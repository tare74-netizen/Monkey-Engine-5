//! Portable, platform-independent Monkey Engine core.
#![forbid(unsafe_code)]

/// Human-facing four-part product build version, independent of ABI versions.
pub fn product_version() -> &'static str { include_str!("../VERSION").trim() }
pub mod archive_metadata_cache;
pub mod extent_inventory;
pub mod archive_envelope;
pub mod lz4_manifest_audit;
pub mod offline_archive;
pub mod parallel;
pub mod memory_cache;
pub mod cache_policy;
pub mod diagnostics;
pub mod storage;
pub mod bananapipe;
pub mod prepared_file;
pub mod multivolume_manifest;
pub mod prepared_volumes;
pub mod engine_registry;
pub mod decoder;
pub mod integrity;
pub mod pipeline;
pub mod adaptive;
pub mod source_view;
pub mod disk_cache;
pub mod stream;
pub mod worker_pool;
pub mod layered_cache;
pub mod source_catalog;
pub mod settings;
pub mod budget_ledger;
pub mod inventory;
pub mod controller;
pub mod guard;
pub mod mounted_file;
pub mod host_stream;
pub mod dual_ram;
pub mod learning;
pub mod path_index;
pub mod local_zstd_reader;
pub mod local_collection;
pub mod multipart_source;
pub mod library_inventory;
pub mod library_manager;
pub mod format_probe;
pub mod read_session;
pub mod banana_maintenance;
pub mod host_workspace;
pub mod assistance_preferences;

pub mod disk_inventory;

pub mod package_metadata;
pub mod title_metadata;
pub mod title_layout;
pub mod persistent_index;

pub mod sparse_mirror;

pub mod home_lifecycle;
pub mod application_runtime;
pub mod application_data;
pub mod application_network;
mod network_preparation;
mod title_read_map;
pub mod title_mount;
pub mod title_view;
pub mod monkey_vfs;
pub mod application_port;
pub mod application_abi;
pub mod application_transport;
pub mod platform_activity;
pub mod platform;
pub mod runtime_observation;
pub mod home_recovery;
pub mod install_recovery;

pub mod title_cache;

pub mod title_profiles;
pub mod component_inventory;

mod archive_origin;

mod atomic_storage;

#[cfg(test)]
mod validation_batches_3_7;
