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

The Modules view checks two optional files in private components storage.
It reads at most 64 bytes per file to identify an ELF64 little-endian x86-64
header. Other containers can be unrecognized. PlayGo preference describes
the requested setting. These checks do not load modules or verify ABI support.

## Verification boundary

Host fixtures simulate the attachment provider and foreground inventory.
The current Ps5HomeService does not expose a native archive attachment.
An internal VFS or Unix reader socket alone cannot make archive paths
available to a separate OS-launched title. Target linking and console
execution require separate verification.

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

Only one empty slot is accepted. Export does not overwrite or remove a
published folder. The scan limits are 80000 nodes, 64 path components,
1023 bytes per relative path and 8 MiB of cumulative path text.
Each transfer step handles at most four 1 MiB reads. Failure, cancellation
or 60 seconds without another step triggers best-effort cleanup of this
job's staging tree. A leftover `title-export.partial` blocks a new export.
Inspect it after shutdown before moving anything. The source remains intact.
A lost final reply can leave a completed copy. Rescan before retrying.
