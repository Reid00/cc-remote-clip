# Ghostty 1.4 defines its ssh function on the first fish_prompt, after conf.d.
# Don't overwrite that function: supply its external ssh backend instead.
if status is-interactive; and test "$TERM_PROGRAM" = ghostty
    set -l features (string split ',' -- "$GHOSTTY_SHELL_FEATURES")
    if contains -- ssh-env $features; or contains -- ssh-terminfo $features
        set -l backend "$HOME/.local/share/cc-remote-clip/ghostty-bin"
        set -l external (command -s ssh 2>/dev/null)
        if test -x "$backend/ssh"; and not string match -q '*:*' -- "$backend"; and contains -- "$external" /usr/bin/ssh /bin/ssh
            set -gx PATH "$backend" $PATH
        end
    end
end
