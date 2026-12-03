# AID application placement

Atomically replace `%APPDATA%/topbar-edge-apps.txt` with two UTF-8 lines.
The first line is the executable filename for the first application after
Start. The second is the executable filename for the last application.
An empty line disables that rule. Matching is case insensitive. Other
applications retain their relative order.

Notify the primary `topbar` window with the registered message
`WinRust.AID.ReloadEdgeApps.v1` and zero for both parameters. Use
`SendMessageTimeoutW`. A result of 1 acknowledges reloading. If topbar is
closed, it reads the file at startup. The order is shared with secondary bars.
