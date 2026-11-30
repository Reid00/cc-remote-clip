# Sourced only in interactive bash/zsh sessions. Ghostty may install its ssh
# function later (first prompt). Leave it in place: +ssh resolves ssh on PATH.
case $- in *i*) ;; *) return 0 ;; esac
[ "${TERM_PROGRAM-}" = ghostty ] || return 0
case ,${GHOSTTY_SHELL_FEATURES-}, in *,ssh-env,*|*,ssh-terminfo,*) ;; *) return 0 ;; esac
_cc_ghost_backend="$HOME/.local/share/cc-remote-clip/ghostty-bin"
if [ -x "$_cc_ghost_backend/ssh" ] && [ "${_cc_ghost_backend#*:}" = "$_cc_ghost_backend" ]; then
    if [ -n "${ZSH_VERSION-}" ]; then
        _cc_ghost_ssh=$(builtin whence -p ssh 2>/dev/null) || _cc_ghost_ssh=
    else
        _cc_ghost_ssh=$(builtin type -P ssh 2>/dev/null) || _cc_ghost_ssh=
    fi
    case $_cc_ghost_ssh in
        /usr/bin/ssh|/bin/ssh) export PATH="$_cc_ghost_backend:$PATH" ;;
    esac
fi
unset _cc_ghost_backend _cc_ghost_ssh
