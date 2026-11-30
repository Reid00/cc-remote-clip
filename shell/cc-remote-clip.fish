# Installed by cc-remote-clip serve. Only wrap interactive system OpenSSH.
# Do not report a hook inherited from a parent shell as installed in this one.
if status is-interactive; and test -x "$HOME/.local/share/cc-remote-clip/cc-remote-clip"; and not abbr --query ssh
    if functions -q ssh
        # A second source of our own conf.d should leave the local marker set.
        if test "$__cc_remote_clip_shell_pid" = "$fish_pid"; and string match -q '*cc-remote-clip/cc-remote-clip*ssh-wrapper*' -- (functions ssh)
            set -gx CC_REMOTE_CLIP_SHELL_HOOK 1
            return 0
        end
    else if contains -- /usr/bin/ssh (command -s ssh 2>/dev/null)
        function ssh --wraps=/usr/bin/ssh --description 'cc-remote-clip interactive SSH'
            if status is-interactive; and test -x "$HOME/.local/share/cc-remote-clip/cc-remote-clip"; and contains -- /usr/bin/ssh (command -s ssh 2>/dev/null)
                "$HOME/.local/share/cc-remote-clip/cc-remote-clip" ssh-wrapper $argv
            else
                command ssh $argv
            end
        end
        set -g __cc_remote_clip_shell_pid $fish_pid
        set -gx CC_REMOTE_CLIP_SHELL_HOOK 1
        return 0
    end
end
set -eg __cc_remote_clip_shell_pid
set -eg CC_REMOTE_CLIP_SHELL_HOOK
return 0
