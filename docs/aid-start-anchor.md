# AID Start anchor

Use `EnumWindows` to find `topbar` and `topbar_second` windows. Select the
bar on the intended monitor with `MonitorFromWindow`. Register
`WinRust.AID.StartAnchor.v1`. Use `SendMessageTimeoutW` with
`SMTO_ABORTIFHUNG | SMTO_BLOCK`, a 50 ms timeout, and `lParam = 0`.
Read the response from the out parameter.

| wParam | Response |
| --- | --- |
| 0 | 1 when the bar is visible and provides a horizontal anchor |
| 1 | Start left X |
| 2 | Bar top Y |
| 3 | Bar bottom Y, exclusive |
| 4 | Start right X, exclusive |
| 5 | Left boundary of the unoccupied interval immediately before Start |
| 6 | Interface revision, 2 in this build |

Coordinates are signed physical pixels in the virtual desktop. Use
per-monitor-v2 for both querying and positioning. Use fields 2 and 3
to center the tool window within the row and fields 1 and 5 to check
the available width. If space is insufficient, hide the inline window
and let the user choose a placement. Do not silently place it above Start.
Revision 2 supports both primary and secondary bars. The interface does
not reserve space or send layout-change notifications.
