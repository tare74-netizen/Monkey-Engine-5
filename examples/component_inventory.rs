// SPDX-License-Identifier: GPL-3.0-or-later
//! Explicit offline inventory of a user-owned component directory or bundle.
use std::{io,path::PathBuf};
use monkey_engine_core::component_inventory;
fn main()->io::Result<()>{
    let mut args=std::env::args_os().skip(1);
    let root=args.next().map(PathBuf::from).ok_or_else(||io::Error::other("usage: component_inventory <private-directory> [version] [kind]"))?;
    let version=args.next();
    let kind=args.next();
    if args.next().is_some(){return Err(io::Error::other("expected directory, optional version and kind"));}
    let components=match version{
        Some(version)=>{
            let version=version.to_str().ok_or_else(||io::Error::other("invalid version"))?;
            let bundle=match kind.as_deref(){
                Some(kind)=>component_inventory::inspect_kind(&root,kind.to_str().ok_or_else(||io::Error::other("invalid kind"))?,version)?,
                None=>component_inventory::inspect_bundle(&root,version)?,
            };
            println!("Bundle {} — inventory only",bundle.version);
            bundle.components
        }
        None=>component_inventory::inventory(&root)?,
    };
    for component in components{
        for b in component.sha256{print!("{b:02x}");}
        println!("  {}  {} bytes",component.name,component.bytes);
    }
    Ok(())
}
