# Sourced at the end of an interactive Bash or zsh startup file. A marker is
# exported for `doctor` only after we actually install the shell function.
case $- in *i*) ;; *) return 0 ;; esac
unset CC_REMOTE_CLIP_SHELL_HOOK
[ -x "$HOME/.local/share/cc-remote-clip/cc-remote-clip" ] || return 0
if builtin alias ssh >/dev/null 2>&1; then return 0; fi
# Login profiles can also source .bashrc. On a second source, recognize the
# installed function; don't mistake a parent's environment for a local hook.
if [ "$(command -v ssh 2>/dev/null)" != /usr/bin/ssh ]; then
    if [ "${_cc_remote_clip_shell_pid-}" = "$$" ] && builtin typeset -f ssh >/dev/null 2>&1; then
        case "$(builtin typeset -f ssh)" in
            *'/cc-remote-clip/cc-remote-clip'*'ssh-wrapper'*) export CC_REMOTE_CLIP_SHELL_HOOK=1 ;;
        esac
    fi
    return 0
fi

function ssh {
    # PATH may change after startup (e.g. a project adds its own SSH client).
    local _cc_ssh
    if [ -n "${ZSH_VERSION-}" ]; then
        _cc_ssh=$(builtin whence -p ssh) || _cc_ssh=
    else
        _cc_ssh=$(builtin type -P ssh) || _cc_ssh=
    fi
    case $- in
        *i*) if [ "$_cc_ssh" = /usr/bin/ssh ] && [ -x "$HOME/.local/share/cc-remote-clip/cc-remote-clip" ]; then
                 "$HOME/.local/share/cc-remote-clip/cc-remote-clip" ssh-wrapper "$@"
                 return $?
             fi ;;
    esac
    command ssh "$@"
}
_cc_remote_clip_shell_pid=$$
export CC_REMOTE_CLIP_SHELL_HOOK=1
