#!/usr/bin/env bash
# Zero-third-party macOS local routing & certificate bootstrap helper for SkyBridge.
# Works both inside a standalone `SkyBridge.app` bundle (`Contents/Helpers/sky-bridge`)
# and inside a source checkout (`target/release/sky-bridge`).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Resolve real desktop user & home even when invoked as root via `sudo` or AppleScript
# `with administrator privileges` (where HOME defaults to /var/root).
TARGET_USER="${SKY_BRIDGE_USER:-${SUDO_USER:-$(stat -f '%Su' /dev/console 2>/dev/null || id -un)}}"
if [[ -n "${SKY_BRIDGE_USER_HOME:-}" ]]; then
  TARGET_HOME="$SKY_BRIDGE_USER_HOME"
elif [[ "$TARGET_USER" == "root" ]]; then
  TARGET_HOME="$HOME"
else
  TARGET_HOME="$(dscl . -read "/Users/$TARGET_USER" NFSHomeDirectory 2>/dev/null | awk '{print $2}' || eval echo "~$TARGET_USER")"
fi

CERT_DIR="${SKY_BRIDGE_CERT_DIR:-$TARGET_HOME/.local/share/sky-bridge-certs}"
CA_CERT="$CERT_DIR/sky-bridge-ca.pem"
LEAF_CERT="$CERT_DIR/chatgpt.com.pem"
LEAF_KEY="$CERT_DIR/chatgpt.com-key.pem"
SPLIT_PORT="${SKY_BRIDGE_SPLIT_PORT:-8443}"
HOSTS_TAG="# sky-bridge-local-route"
PF_ANCHOR="com.skybridge.local"
PF_CHILD_ANCHOR="com.apple/$PF_ANCHOR"
PF_ANCHOR_FILE="/etc/pf.anchors/$PF_ANCHOR"
WATCHDOG_DIR="/Library/Application Support/SkyBridge"
WATCHDOG_BIN="$WATCHDOG_DIR/sky-bridge-route-watchdog"
WATCHDOG_SOCK="/var/run/sky-bridge-route-watchdog.sock"
WATCHDOG_LOG="/var/log/sky-bridge-route-watchdog.log"
LEGACY_PF_LOADER_SCRIPT="$WATCHDOG_DIR/load_pf_route.sh"
LAUNCH_DAEMON_PLIST="/Library/LaunchDaemons/com.skybridge.route.plist"

# Legacy identifiers cleaned up automatically during bootstrap / off / uninstall
LEGACY_HOSTS_TAG="# skydive-local-dev-route"
LEGACY_PF_ANCHOR="com.skydive.local"
LEGACY_PF_ANCHOR_FILE="/etc/pf.anchors/$LEGACY_PF_ANCHOR"
LEGACY_PF_LOADER_DIR="/Library/Application Support/SkydiveBridge"
LEGACY_LAUNCH_DAEMON_PLIST="/Library/LaunchDaemons/com.skydive.bridge.route.plist"
LEGACY_CA_CERT="$TARGET_HOME/.local/share/skydive-local-certs/skydive-local-ca.pem"

run_priv() {
  if [[ "$EUID" -eq 0 ]]; then
    "$@"
  else
    sudo "$@"
  fi
}

resolve_bridge_bin() {
  local candidates=(
    "${SKY_BRIDGE_BIN:-}"
    "$SCRIPT_DIR/../Helpers/sky-bridge"
    "$SCRIPT_DIR/sky-bridge"
    "$REPO_ROOT/target/release/sky-bridge"
    "$REPO_ROOT/target/debug/sky-bridge"
  )
  for c in "${candidates[@]}"; do
    if [[ -n "$c" && -x "$c" ]]; then
      echo "$c"
      return 0
    fi
  done
  return 1
}

usage() {
  cat <<EOF
Usage: $0 <bootstrap|on|off|uninstall|init-cert|install-watchdog|upgrade-watchdog|status>

Commands:
  bootstrap  One-click setup: generate local Root CA & leaf certs, trust CA in macOS Keychain,
             and install the on-demand Route Watchdog LaunchDaemon (activates /etc/hosts + pf
             ONLY while sky-bridge is alive in Custom mode; auto-cleans on Official/exit/crash/reboot).
  on         Alias for bootstrap.
  upgrade-watchdog  Replace the installed route service only, preserving certificates and settings.
  off        Stop & remove Route Watchdog LaunchDaemon, pf anchor rules, and /etc/hosts entries.
  uninstall  Run 'off' and remove SkyBridge Local Root CA from Keychain trust.
  init-cert  Generate local Root CA & leaf certs and add CA to macOS Keychain trust.
  status     Show certificate trust, Route Watchdog daemon/socket, pfctl anchor, and /etc/hosts status.
EOF
}

cleanup_legacy_hooks() {
  if [[ -f "$LEGACY_LAUNCH_DAEMON_PLIST" ]]; then
    run_priv /bin/launchctl bootout system "$LEGACY_LAUNCH_DAEMON_PLIST" >/dev/null 2>&1 || true
    run_priv rm -f "$LEGACY_LAUNCH_DAEMON_PLIST"
  fi
  run_priv rm -rf "$LEGACY_PF_LOADER_DIR" "$LEGACY_PF_ANCHOR_FILE" /tmp/skydive_pf_anchor.conf >/dev/null 2>&1 || true
  run_priv /sbin/pfctl -a "$LEGACY_PF_ANCHOR" -F all >/dev/null 2>&1 || true
  if grep -q "$LEGACY_HOSTS_TAG" /etc/hosts 2>/dev/null; then
    run_priv sed -i.bak "/$LEGACY_HOSTS_TAG/d" /etc/hosts
  fi
}

ensure_certs() {
  echo "Verifying pure-Rust local TLS certificates in $CERT_DIR ..."
  local bridge_bin=""
  if bridge_bin="$(resolve_bridge_bin)"; then
    if [[ "$EUID" -eq 0 && "$TARGET_USER" != "root" ]]; then
      mkdir -p "$CERT_DIR"
      chown "$TARGET_USER":staff "$CERT_DIR" || true
      sudo -u "$TARGET_USER" env HOME="$TARGET_HOME" "$bridge_bin" --init-certs --cert-dir "$CERT_DIR"
    else
      env HOME="$TARGET_HOME" "$bridge_bin" --init-certs --cert-dir "$CERT_DIR"
    fi
  elif [[ -f "$REPO_ROOT/Cargo.toml" ]] && command -v cargo >/dev/null 2>&1; then
    (cd "$REPO_ROOT" && env HOME="$TARGET_HOME" cargo run --release -p sky-bridge -- --init-certs --cert-dir "$CERT_DIR")
  else
    echo "Error: sky-bridge binary not found next to $SCRIPT_DIR" >&2
    exit 1
  fi
}

trust_ca_cert() {
  if [[ "${SKY_BRIDGE_SKIP_CERT_TRUST:-0}" == "1" ]]; then
    echo "Skipping Root CA trust step (SKY_BRIDGE_SKIP_CERT_TRUST=1)."
    return 0
  fi
  if /usr/bin/security verify-cert -c "$LEAF_CERT" -p ssl >/dev/null 2>&1; then
    echo "Local SkyBridge Root CA is already trusted (system-wide)."
    return 0
  fi
  if [[ "$EUID" -eq 0 && "$TARGET_USER" != "root" ]]; then
    local target_uid=""
    target_uid="$(id -u "$TARGET_USER" 2>/dev/null || true)"
    if [[ -n "$target_uid" ]] && \
       /bin/launchctl asuser "$target_uid" /usr/bin/security verify-cert -c "$LEAF_CERT" -p ssl >/dev/null 2>&1; then
      echo "Local SkyBridge Root CA is already trusted (user login keychain)."
      return 0
    fi
    if sudo -u "$TARGET_USER" env HOME="$TARGET_HOME" /usr/bin/security verify-cert -c "$LEAF_CERT" -p ssl >/dev/null 2>&1; then
      echo "Local SkyBridge Root CA is already trusted (user login keychain)."
      return 0
    fi
  fi
  if [[ "$EUID" -eq 0 ]]; then
    echo "Trusting $CA_CERT in /Library/Keychains/System.keychain ..."
    /usr/bin/security add-trusted-cert -d -r trustRoot \
      -k /Library/Keychains/System.keychain "$CA_CERT"
  else
    echo "Trusting $CA_CERT in $TARGET_HOME/Library/Keychains/login.keychain-db ..."
    /usr/bin/security add-trusted-cert -r trustRoot \
      -k "$TARGET_HOME/Library/Keychains/login.keychain-db" "$CA_CERT"
  fi
}

install_route_watchdog() {
  cleanup_legacy_hooks
  local bridge_bin=""
  if ! bridge_bin="$(resolve_bridge_bin)"; then
    echo "Error: sky-bridge binary not found next to $SCRIPT_DIR (required to install Route Watchdog)" >&2
    exit 1
  fi

  run_priv mkdir -p /etc/pf.anchors "$WATCHDOG_DIR"
  run_priv rm -f "$LEGACY_PF_LOADER_SCRIPT"

  # Stop any existing Watchdog cleanly before replacing its root-owned binary
  if [[ -f "$LAUNCH_DAEMON_PLIST" ]]; then
    run_priv /bin/launchctl bootout system "$LAUNCH_DAEMON_PLIST" >/dev/null 2>&1 || true
  fi
  run_priv rm -f "$WATCHDOG_SOCK"

  # Install root-owned copy of sky-bridge as the privileged Route Watchdog daemon
  run_priv cp "$bridge_bin" "$WATCHDOG_BIN"
  run_priv chown root:wheel "$WATCHDOG_BIN"
  run_priv chmod 755 "$WATCHDOG_BIN"

  local tmp_plist="/tmp/com.skybridge.route.$$.plist"
  cat >"$tmp_plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.skybridge.route</string>
  <key>ProgramArguments</key>
  <array>
    <string>$WATCHDOG_BIN</string>
    <string>--route-watchdog</string>
    <string>--split-tls-addr</string>
    <string>127.0.0.1:$SPLIT_PORT</string>
    <string>--watchdog-socket</string>
    <string>$WATCHDOG_SOCK</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>$WATCHDOG_LOG</string>
  <key>StandardErrorPath</key>
  <string>$WATCHDOG_LOG</string>
</dict>
</plist>
EOF
  run_priv mv "$tmp_plist" "$LAUNCH_DAEMON_PLIST"
  run_priv chown root:wheel "$LAUNCH_DAEMON_PLIST"
  run_priv chmod 644 "$LAUNCH_DAEMON_PLIST"

  run_priv /bin/launchctl bootstrap system "$LAUNCH_DAEMON_PLIST" >/dev/null 2>&1 || true
  run_priv /bin/launchctl kickstart -k system/com.skybridge.route >/dev/null 2>&1 || true

  # Wait up to 3s for Watchdog Unix socket to come online (starts with clean /etc/hosts)
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
    if [[ -S "$WATCHDOG_SOCK" ]]; then
      break
    fi
    sleep 0.2
  done

  if [[ -S "$WATCHDOG_SOCK" ]]; then
    echo "Route Watchdog LaunchDaemon ready ($WATCHDOG_SOCK, lo0 :443 -> :$SPLIT_PORT on-demand)."
  else
    echo "Warning: Watchdog LaunchDaemon registered, but $WATCHDOG_SOCK did not appear within 3s (check $WATCHDOG_LOG)." >&2
  fi
}

upgrade_route_watchdog() (
  # Upgrade an existing installation without running bootstrap, touching the
  # user's keychain, or changing launchd configuration.
  if [[ "$EUID" -ne 0 ]]; then
    echo "Updating the Route Watchdog requires administrator authorization." >&2
    exit 1
  fi
  local src staged backup
  src="$(resolve_bridge_bin)"
  [[ -x "$WATCHDOG_BIN" && ! -L "$WATCHDOG_BIN" && -f "$LAUNCH_DAEMON_PLIST" ]] || {
    echo "Route Watchdog is missing. Run setup first." >&2
    exit 1
  }
  staged="$(/usr/bin/mktemp "$WATCHDOG_DIR/.update.XXXXXXXX")"
  backup="$WATCHDOG_DIR/sky-bridge-route-watchdog.previous"
  trap '/bin/rm -f "$staged"' EXIT
  /usr/bin/install -o root -g wheel -m 0755 "$src" "$staged"
  /usr/bin/codesign --verify --strict "$staged"
  /bin/cp -p "$WATCHDOG_BIN" "$backup"
  /bin/launchctl bootout system/com.skybridge.route
  if /bin/mv -f "$staged" "$WATCHDOG_BIN" &&
     /bin/launchctl bootstrap system "$LAUNCH_DAEMON_PLIST"; then
    for _ in {1..40}; do
      if [[ -S "$WATCHDOG_SOCK" ]] &&
         printf 'STATUS\n' | /usr/bin/nc -w 1 -U "$WATCHDOG_SOCK" | /usr/bin/grep -q ' PF3$'; then
        echo "Route Watchdog updated."
        exit 0
      fi
      /bin/sleep 0.15
    done
  fi
  /bin/launchctl bootout system/com.skybridge.route >/dev/null 2>&1 || true
  /bin/mv -f "$backup" "$WATCHDOG_BIN"
  /bin/launchctl bootstrap system "$LAUNCH_DAEMON_PLIST"
  echo "Could not verify the updated Route Watchdog. Restored the previous version." >&2
  exit 1
)

remove_pf_and_hosts() {
  cleanup_legacy_hooks
  if [[ -f "$LAUNCH_DAEMON_PLIST" ]]; then
    run_priv /bin/launchctl bootout system "$LAUNCH_DAEMON_PLIST" >/dev/null 2>&1 || true
    run_priv rm -f "$LAUNCH_DAEMON_PLIST"
  fi
  run_priv rm -f "$WATCHDOG_BIN" "$WATCHDOG_BIN.previous" "$WATCHDOG_SOCK" "$LEGACY_PF_LOADER_SCRIPT" "$PF_ANCHOR_FILE" /tmp/sky_bridge_pf_anchor.conf
  run_priv /sbin/pfctl -a "$PF_ANCHOR" -F nat >/dev/null 2>&1 || true
  run_priv /sbin/pfctl -a "$PF_CHILD_ANCHOR" -F nat >/dev/null 2>&1 || true
  if grep -q "$HOSTS_TAG" /etc/hosts 2>/dev/null; then
    run_priv sed -i.bak "/$HOSTS_TAG/d" /etc/hosts
    run_priv /usr/bin/dscacheutil -flushcache || true
    run_priv /usr/bin/killall -HUP mDNSResponder || true
  fi
  echo "Route Watchdog LaunchDaemon, pf anchor, and /etc/hosts entries removed; clean system routing restored."
}

cmd="${1:-status}"

case "$cmd" in
  init-cert)
    ensure_certs
    trust_ca_cert
    echo "Certificates ready:"
    echo "  CA:   $CA_CERT"
    echo "  Cert: $LEAF_CERT"
    echo "  Key:  $LEAF_KEY"
    ;;
  bootstrap|on)
    ensure_certs
    trust_ca_cert
    install_route_watchdog
    ;;
  install-watchdog)
    ensure_certs
    install_route_watchdog
    ;;
  upgrade-watchdog)
    upgrade_route_watchdog
    ;;
  off)
    remove_pf_and_hosts
    ;;
  uninstall)
    remove_pf_and_hosts
    if [[ -f "$CA_CERT" ]]; then
      run_priv /usr/bin/security remove-trusted-cert -d "$CA_CERT" >/dev/null 2>&1 || true
      /usr/bin/security remove-trusted-cert "$CA_CERT" >/dev/null 2>&1 || true
    fi
    if [[ -f "$LEGACY_CA_CERT" ]]; then
      run_priv /usr/bin/security remove-trusted-cert -d "$LEGACY_CA_CERT" >/dev/null 2>&1 || true
      /usr/bin/security remove-trusted-cert "$LEGACY_CA_CERT" >/dev/null 2>&1 || true
    fi
    echo "Full uninstall complete (routing, LaunchDaemon, and local CA trust removed)."
    ;;
  status)
    echo "=== Certificates ($CERT_DIR) ==="
    ls -l "$CA_CERT" "$LEAF_CERT" "$LEAF_KEY" 2>/dev/null || echo "  (not generated yet; run '$0 bootstrap')"
    if [[ -f "$LEAF_CERT" ]] && /usr/bin/security verify-cert -c "$LEAF_CERT" -p ssl >/dev/null 2>&1; then
      echo "  Trust: OK (trusted by macOS Keychain)"
    else
      echo "  Trust: NOT TRUSTED"
    fi
    echo "=== Route Watchdog LaunchDaemon ==="
    ls -l "$LAUNCH_DAEMON_PLIST" "$WATCHDOG_BIN" 2>/dev/null || echo "  (not installed)"
    if [[ -S "$WATCHDOG_SOCK" ]]; then
      echo "  Socket: READY ($WATCHDOG_SOCK)"
    else
      echo "  Socket: NOT RUNNING ($WATCHDOG_SOCK)"
    fi
    echo "=== pfctl Anchor ($PF_ANCHOR) ==="
    sudo -n /sbin/pfctl -a "$PF_ANCHOR" -s nat 2>/dev/null || echo "  (inactive or requires sudo to inspect)"
    sudo -n /sbin/pfctl -a "$PF_CHILD_ANCHOR" -s nat 2>/dev/null || echo "  (child inactive or requires sudo to inspect)"
    echo "=== /etc/hosts ==="
    grep "$HOSTS_TAG" /etc/hosts || echo "  (clean — default DNS active)"
    ;;
  *)
    usage
    exit 1
    ;;
esac
