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
