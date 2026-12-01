# Sourced (POSIX sh): loads the test hosts from $HL_HOSTS_ENV, default ~/.config/hyprlayer-dev/hosts.env.
# Variables already set win. See scripts/hosts.env.example.
hl_hosts_env=${HL_HOSTS_ENV:-${XDG_CONFIG_HOME:-$HOME/.config}/hyprlayer-dev/hosts.env}
if [ -f "$hl_hosts_env" ]; then
  while IFS= read -r hl_line || [ -n "$hl_line" ]; do
    case $hl_line in
      HL_*=*)
        hl_key=${hl_line%%=*}
        case $hl_key in *[!A-Z0-9_]*) continue ;; esac
        eval "[ -n \"\${$hl_key:-}\" ]" || { eval "$hl_key=\${hl_line#*=}"; export "$hl_key"; }
        ;;
    esac
  done < "$hl_hosts_env"
fi

# hl_need VAR...: fails with a pointer to the config for each unset one.
hl_need() {
  for hl_var; do
    eval "[ -n \"\${$hl_var:-}\" ]" || {
      echo "$hl_var is unset: set it in $hl_hosts_env (see scripts/hosts.env.example) or the environment" >&2
      return 1
    }
  done
}
