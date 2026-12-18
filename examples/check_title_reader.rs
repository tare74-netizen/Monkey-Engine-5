// SPDX-License-Identifier: GPL-3.0-or-later
//! Independent, read-only client. Run on the same host as the management service.
#[cfg(unix)]
fn main() -> std::io::Result<()> {
    use monkey_engine_core::title_view::{socket::SocketTitle, TitleView};
    use std::{env, io, path::Path};
    let args: Vec<_> = env::args().skip(1).collect();
    let [path, generation, title] = args.as_slice() else {
        return Err(io::Error::other("usage: check_title_reader SOCKET GENERATION TITLE_ID"));
    };
    let mut view = SocketTitle::connect(Path::new(path), generation.parse().map_err(io::Error::other)?, title)?;
    view.check_home()?;
    let first = view.page("", None)?;
    println!("Title ID matched. Boot sample read. First root page contains {} entries.", first.len());
    println!("No platform mount or launch requested.");
    Ok(())
}

#[cfg(not(unix))]
fn main() {
    eprintln!("This example requires a Unix domain socket.");
    std::process::exit(2);
}
