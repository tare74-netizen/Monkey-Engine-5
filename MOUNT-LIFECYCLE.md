# Mounted title lifecycle

The management loop tracks a launch against one reader generation, Home
generation and application ID. Before requesting launch it rechecks the
prepared namespace and asks the attachment provider to confirm the binding.
An explicitly observed Home start can also establish a session.

A launch request stays pending until the foreground application matches.
An idle sample before a confirmed start cannot prove exit. Suspension retains
the reader and a working local connection between frames. Incomplete frames
still time out. Resume requires the same foreground identifier if recorded.
An unknown observation leaves the session held. Explicit provider events
must be consecutive within the current launch.

After an observed run reaches idle, the owner checkpoints and closes through
the ordinary detach path. The native inventory requires repeated clean
samples. A failed detach requires an explicit retry. The owner preserves
registrations it only observed. The browser displays the session and can
retry cleanup without driving the lifecycle clock.

The management process creates `/data/monkey-management-v1/plugins` on
the internal SSD with mode 0700. The directory can remain empty. Files
survive restarts and are separate from title caches and export storage.
The Modules view reserves the following filenames.

| Role | File |
| --- | --- |
| Future Monkey VFS runtime | `monkey-vfs.sprx` |
| AMPR | `libSceAmpr.sprx` |
| PlayGo | `libScePlayGo.sprx` |
| App Content | `libSceAppContent.sprx` |
| Game Update | `libSceGameUpdate.sprx` |
| Entitlement Access | `libSceNpEntitlementAccess.sprx` |

No placeholder binaries are written. The existing VFS static client is a
separate build artifact. AMPR and PlayGo retain read-only fallback to
`components` when their plugin file is absent. A malformed file stays
visible and never silently falls back. Inspect plugin files computes SHA-256
on request. Keep the directory stable during inspection. These are storage
slots only. No plugin loader, launch provider or runtime binaries are included.

The Modules view reports the header for each named slot.
It reads at most 64 bytes per file to identify an ELF64 little-endian x86-64
header. Other containers can be unrecognized. PlayGo preference describes
the requested setting. These checks do not load modules or verify ABI support.

## Verification boundary

Host fixtures simulate the attachment provider and foreground inventory.
The current Ps5HomeService does not expose a native archive attachment.
An internal VFS or Unix reader socket alone cannot make archive paths
available to a separate OS-launched title. Target linking and console
execution require separate verification.

## Home actions and recovery

**Mount and launch** is available only with an archive attachment provider.
One request checks the selected title and reader generation, checks Home
files, attaches the reader, and registers or observes Home. Submission
requires a fresh installed-title observation, exact attachment and idle
status. An accepted request remains pending until foreground confirmation.
The action never exports files or substitutes an installed copy.

If registration or launch cannot be confirmed, inspect the reader status.
An attached reader can be unmounted explicitly. A lost browser reply triggers
a status read, never another launch. A failed detach is checked once against
the provider. Confirmed absence permits cleanup. Uncertain or conflicting
ownership retains the reader. A failed exit cleanup waits for explicit
operator retry even if Home tracking has already ended.

## Why a direct mount needs a provider

The RC8 source reference used separate filesystem overlays, an archive
runtime and launch lifecycle management. The current directory registration
service takes a real directory. It cannot consume a Monkey VFS socket as a
directory. The C client serves cooperating applications only. The direct
action stays hidden on the current PS5 backend. No legacy runtime is bundled
by this workflow.

## Optional full local export

An open title reader can produce an ordinary directory for the existing
folder registration workflow. This is a full uncompressed copy, independent
of the block cache and its write allowance. It does not implement a live OS
mount. Use a trusted management network and allow enough free space for the
entire title plus filesystem overhead. No free-space reservation is made.

To opt in on the management host, use the private management directory
`/data/monkey-management-v1` and configure the following before startup.

1. Create an empty, owner-only directory named `title-export` (mode 0700).
   Add its exact absolute path to the local roots in
   `/data/monkey-management.conf` and select that root in the UI.
   Keep the management directory and staging tree outside all scanned roots.
2. Put a positive decimal size limit in MiB in the regular file
   `title-export-mib` beside that directory. The maximum is 4194304 MiB.
   Keep the private tree exclusive to this application during the operation.
3. Open an unattached title reader. Select **Export full title to local
   folder** and confirm. Keep the page connected. Local, direct, network
   and dual readers all use the same generation-bound title port.
4. After publication the page closes the reader and selects the exported
   folder. Review the selection and explicitly choose registration or
   registration with launch. The OS may depend on the directory after
   registration. Keep it in place.

Alternatively choose **Export, register and launch**. This option requires
directory registration and an available installation journal. The initial
check rejects an existing installation or unresolved installation status.
Keep the page connected until registration is submitted. The browser checks
the returned reader generation and title ID, closes that reader, rescans
local storage and selects the exact exported path. If any check fails, the
completed folder remains available for review. After submission the owner
tracks registration and the cancellable launch countdown without the browser.
Cancelling the countdown does not undo registration.

Only one empty slot is accepted. Export does not overwrite or remove a
published folder. The scan limits are 80000 nodes, 64 path components,
1023 bytes per relative path and 8 MiB of cumulative path text.
Each transfer step handles at most four 1 MiB reads. Failure, cancellation
or 60 seconds without another step triggers best-effort cleanup of this
job's staging tree. A leftover `title-export.partial` blocks a new export.
Inspect it after shutdown before moving anything. The source remains intact.
A lost final reply can leave a completed copy. Rescan before retrying.

### Console filesystem observations

**Check Home files** checks the reader first, then reports whether the console
exposes a FUSE character device and whether the SDK filesystem inventory
lists FUSE, NFS, nullfs or unionfs. Missing access, unknown record layouts
and unavailable queries return unknown. Only the known flags reach the web UI.
This check never mounts a filesystem or starts a process. A registered
filesystem family alone proves neither permission nor compatibility with
the application launcher. Directory overlays require an existing tree.
The optional Linux FUSE adapter exercises the engine through normal file
operations on a host. It cannot grant a console title access to that mount.

### Private PS5 folder view

In Banana Drive select a validated extracted local title and choose **Mount
folder read-only**. A completed full export can also be selected after a
rescan and closing its reader. This requests a single SDK nullfs mount at
`/data/monkey-management-v1/folder-view-v1` with read-only, nosuid and
noexec flags. Support and permissions depend on the console. The service
requires a fresh empty mountpoint, checks statfs source, type, flags and
filesystem identity, then reads title metadata and a boot sample from the
mounted path. No system directory is overlaid.

**Unmount folder** requires idle state and a matching session ticket.
The service rechecks the filesystem identity before ordinary unmount and
removes only the original empty mountpoint. Busy or changed mounts are
never forcibly removed. After abnormal process exit, an existing mountpoint
blocks new requests. Inspect the console state before retrying. Keep the
source present throughout. The view is for read-only file access and is
separate from Home registration and direct streaming of packed titles.

### Export and mount from a title reader

With the empty export slot configured above, choose **Export full title and
mount read-only** on an open local, direct, network or dual reader. A negative
nullfs observation stops the action before copying. Unknown support still
allows an explicit attempt. Keep the page open. The UI checks the title and
reader generation, publishes the complete uncompressed copy, closes the
reader, rescans and requests a private view of the exact exported path.
Only a confirmed read-only view of that title counts as success. If mounting
fails, use the exported folder in Banana Drive to retry without copying again.
Unmount leaves the copy in place. This workflow does not stream on demand,
install packages, register Home or launch an application.

## Console verification checklist

Run `CARGO_BUILD_JOBS=3 bash tools/verify-management-wsl.sh` and retain
the revision and summary. Host FUSE and SDK link success do not establish
console behavior. Use a disposable test title with a known ID.

1. With empty plugin storage, confirm the six slots are listed and loading
   is disabled. Check Home files and record the filesystem observations.
2. On an extracted folder, verify a read-only mount and ordinary unmount.
   Confirm the original folder is intact. This view cannot execute a title.
3. For an installed application, request launch once. Record acceptance,
   observed start and observed exit separately. An interrupted status poll
   should recover without another launch. A different launch generation
   must not count as a start for this request.
4. For a packed title, check VFS and confirm the title and generation.
   The remaining integration is an authorized consumer that actually serves
   the launched application's file requests and confirms attachment and
   release. Neither plugin inventory nor full export proves direct playback.

## Monkey Mount 5 Media shortcut

The console build attempts a single web shortcut registration after the
management listener starts and the application observes idle. The tile uses
ID `MMNT50001`, the project's 512×512 RC8 icon (`rc6/newui/icon0.png` in
Monkey-Mount tag v4.4-rc8), and the configured management port on 127.0.0.1.
When the main listener uses a LAN address, the local listener shares the
same controller. The underlying management process must already be running.

Check the console log for the Media shortcut result. The SDK request is
limited to this title. Existing title data, conflicting ownership markers
and changed ports are left untouched. Keep the port stable. Registration
evidence does not establish Media visibility. Verify the tile opens the UI
and that the LAN view shows the same state. The shortcut cannot boot an ELF
or start an archived title.
