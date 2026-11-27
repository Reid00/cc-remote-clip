-- Never read the title, command line or contents of the terminal. Recheck the
-- *same* focused surface and foreground job in the same script as the paste.
on run argv
    tell application id "com.mitchellh.ghostty"
        if not frontmost then error "Ghostty is not frontmost"
        set pane to focused terminal of selected tab of front window
        set paneID to (id of pane) as text
        set jobPID to (pid of pane) as text
        set device to (tty of pane) as text
        if item 1 of argv is "snapshot" then return paneID & linefeed & jobPID & linefeed & device
        if paneID is not item 2 of argv or jobPID is not item 3 of argv or device is not item 4 of argv then error "Ghostty focus or foreground process changed; paste cancelled"
        if item 1 of argv is "paste" then
            input text (item 5 of argv) to pane
        else if item 1 of argv is "pass" then
            send key "v" modifiers "control" to pane
        else
            error "Unknown operation"
        end if
    end tell
end run
