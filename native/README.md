# Monkey VFS native client

This optional Unix static library lets a cooperating C or C++ application
read a prepared title through the management process. It uses the existing
Monkey Engine socket protocol and title map. No export directory, second
decoder or package installation is required.

## Linux and WSL

Build with `cargo build --locked --release --example monkey_vfs_client`.
Include `native/monkey_vfs.h` and link the application objects followed by
`target/release/examples/libmonkey_vfs_client.a -ldl -lpthread -lm`.
The host archive targets the host architecture and runtime.

Before starting management, create an owner-only directory named
`reader-v1` under the private management root. Both directories must be
canonical and have mode 0700. The application creates `reader-v1/title.sock`.
If the socket already exists, startup leaves that endpoint untouched.
Open a title reader and use its current generation and title ID. Run the
client on the same host, outside the thread polling management requests.
One session owns the connection. For an inherited connected Unix stream,
pass its descriptor to `mmv_connect_fd` and close the original after the call.
Use a fresh stream after connection failure.

```c
#include "monkey_vfs.h"

int read_sample(const char *socket_path, uint64_t generation, const char *title,
                const char *relative_path, uint64_t offset, unsigned char buf[4096]) {
    mmv_session *s = mmv_connect(socket_path, generation, title);
    if (!s) return MMV_IO;
    uint64_t file;
    int result = mmv_open(s, relative_path, &file);
    if (result == 0) {
        result = mmv_pread(s, file, offset, buf, 4096);
        mmv_close(s, file);
    }
    mmv_disconnect(s);
    return result;
}
```

Keep a session for repeated reads. Up to 256 file handles share the
connection. Reads use explicit offsets and return at most 1 MiB per call.
The client starts a small worker on connection. Every four seconds it
checks the root directory over the same connection. This keeps the reader
available through ordinary pauses without fetching file contents. The
server still times out incomplete requests. The client cannot guarantee a
connection across process suspension or server shutdown. Stop all callers
before disconnect. Disconnect interrupts a pending check and joins the
worker. Never reuse a disconnected session or redirect an old handle to
a new title. A new session must open its own files.

The active reader panel shows a client after the first successful reply.
Its counters cover completed, nonempty socket data replies for the current
reader generation. They include the client's metadata and boot sample
reads. They exclude heartbeat, list and stat replies. These numbers measure
bytes sent to the client, not physical storage traffic or game startup.

## Checks

Run `bash tools/check-native-vfs.sh` for a separate C process connected to
the Rust owner over a Unix socket pair. The test reads a synthetic title
across a raw/ZSTD block boundary, waits 12 seconds, and runs two concurrent
callers. Pair mode also checks rejection of stale identities and a forced
disconnect. Set
`MONKEY_REQUIRE_READER_SOCKET=1` for a named socket instead. This mode is
included in `bash tools/verify-management-wsl.sh`.

This API requires consumer integration. It does not publish an operating
system mount, intercept file calls or change PS5 Home registration. A host
test cannot verify console compatibility.

## Reader diagnostics

Open **Browse reader files** on an idle, unattached reader and choose
**Sample** beside a nonempty file. Files up to 192 KiB are read once.
Larger files use disjoint 64 KiB windows at the start, middle and end.
The browser receives timing and counts only. This check can warm RAM.
It tests selected ranges, not whole-file integrity, sustained throughput,
native attachment or launch. The management process performs the sample
in-process, so it does not increment the external client counters.

Both the sample report and the live VFS panel show observed local and LAN
block reads, SSD cache hits, and packed and decoded RAM hits. These count
different stages and should not be added to estimate request counts.
Local means a local source, including direct SSD or USB. SSD cache hits
are specific to the cache. Loose files can bypass block accounting.
The live panel only includes operations for fully sent data frames.

Sampling, explicit Home checks and full local exports temporarily suspend
local gameplay learning and new assistance offers. A remote server can
still observe its own network reads.

## Management build checks

Run `bash tools/verify-management-wsl.sh` from the repository root in WSL.
It defaults to three Cargo build jobs unless CARGO_BUILD_JOBS is set.
The first check compiles the staged Rust modules and embedded web files
on the host before the SDK build. Run that check independently with
`bash tools/probe-platform-link.sh --host --check-management`.

The WSL script requests a second link using the same ABI11 SDK profile.
For this build alone use
`bash tools/build-ps5-management.sh --with-vfs-client` with the same SDK,
CC and AR variables as the management build. The default management-only
build still works without this flag.

The retained directory contains the management ELF and, if the client
link succeeds, the target static archive, header, link-only client ELF
and client.sha256. The client probe references all eight functions without
opening a reader. Do not deploy the link probe. Linking does not test
console execution, socket permissions or native archive attachment.

### Live read check

With an idle, unattached reader, browse its files and choose **Check VFS** on a nonempty file.
The management process opens a private Unix socket pair and runs a Rust client against
the current generation. It checks the file size and reads up to 192 KiB in one or three
windows. The browser receives counts and timing only. These reads can warm RAM and
are excluded from local learning and delivery counters. The check does not require
the named listener or exercise an external C client, an OS mount or a game launch.

Run `bash tools/verify-management-wsl.sh` from the repository root.
Each run prints a compact summary and saves it beside the logs in
`target/management-check.*/summary.txt`. A failed run preserves the failing exit code.

### Read-only host mount

On Linux or WSL with libfuse3 development headers, pkg-config, Python 3 and
fusermount3, run `bash tools/check-fuse-mount.sh`. The WSL verification script
also runs this check when the headers are available. Look for **FUSE mount: PASS**.
A skipped mount means the operating system path was not exercised. The test
uses a synthetic title, checks pagination, loose and packed reads across a block
boundary, EOF and write rejection, then unmounts. No console is contacted.

To inspect a live reader on the same host, create an empty 0700 directory
outside the source and private reader trees. Use an absolute path.
Run `target/monkey-vfs-mount SOCKET GENERATION TITLE_ID DIRECTORY` in the
foreground. Use `fusermount3 -u DIRECTORY` from another terminal before
closing the reader. The mount is owner-only, read-only and noexec. It holds
the single reader connection. There is no automatic reconnect or generation
switch. This host utility is not part of the console executable.

### Connect at application startup

A cooperating application that knows its own title ID can use
`mmv_connect_active(socket_path, title_id)` instead of passing a generation
from the management UI. Open the reader first. The client requests the current
generation for the exact ID over the private socket, then checks metadata
and a boot sample over that same connection. No export is performed.
Every data request still requires that generation. Replacing the reader
invalidates the connection. Disconnect and explicitly open another session.
Use the generation-specific API when distinguishing two versions of one title.
This requires linking the client and making reads through it. It does not
redirect arbitrary applications or enable Home registration.
