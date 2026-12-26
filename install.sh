#!/usr/bin/env bash
# earth-native installer (per user, no root). One line for any Linux desktop:
#
#   curl -fsSL https://github.com/24bit192kHz/earth-native/releases/latest/download/install.sh | bash
#
# It fetches the ready-made program for this machine and the ready-made
# textures, and starts the wallpaper. Run from an unpacked release it installs
# that one; from a source checkout it builds with cargo first. It writes to
#   ~/.local/bin/earth-native
#   ~/.local/share/earth-native/   (textures, live feed)
#   ~/.config/systemd/user/        (starts it with the session)
#   ~/.config/autostart/           (the same without systemd)
#
# Options (after `| bash -s --` in the one-line form):
#   --full          every texture at full resolution, 6 GB (the default)
#   --light         the Earth at 1.2 km instead of 0.3 km, planets at 4K, 0.7 GB
#   --no-textures   the program only (your textures stay)
#   --no-weather    without the live clouds, aurora, ice and snow
#   --panel         also the control panel (needs Quickshell)
#   --no-start      install, but do not start or enable anything
#   --uninstall     remove everything but the textures (--purge: those too)
set -euo pipefail

repository="https://github.com/24bit192kHz/earth-native"
releases="${EARTH_NATIVE_RELEASES:-$repository/releases/latest/download}"

usage() {
    cat <<'EOF'
usage: install.sh [--full | --light | --no-textures] [--no-weather] [--panel] [--no-start]
       install.sh --uninstall [--purge]
  --full         every texture at full resolution, 6 GB (the default)
  --light        the Earth at 1.2 km instead of 0.3 km, planets at 4K, 0.7 GB
  --no-textures  the program only (your textures stay)
  --no-weather   without the live clouds, aurora, ice and snow
  --panel        also the control panel (needs Quickshell)
  --no-start     install, but do not start or enable anything
EOF
}
say() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
fail() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# Everything runs from main, called on the last line: a download cut short
# half way runs nothing.
main() {
    local sets="" weather=1 panel=0 start=1 uninstall=0 purge=0 arg
    for arg in "$@"; do
        case "$arg" in
            --full) sets=full ;;
            --light) sets=light ;;
            --no-textures) sets=none ;;
            --no-weather) weather=0 ;;
            --panel) panel=1 ;;
            --no-start | --no-enable) start=0 ;;
            --uninstall) uninstall=1 ;;
            --purge) purge=1 ;;
            -h | --help) usage; exit 0 ;;
            *) usage >&2; fail "unknown option: $arg" ;;
        esac
    done
    [[ -n "${HOME:-}" ]] || fail "HOME is not set"
    if [[ "$(uname -s)" != Linux ]]; then
        fail "this installer is for Linux; see $repository#install"
    fi
    [[ $EUID -ne 0 || -n "${EARTH_NATIVE_ALLOW_ROOT:-}" ]] || fail "run it as your own user, not as root"

    bin_dir="$HOME/.local/bin"
    data_dir="${XDG_DATA_HOME:-$HOME/.local/share}/earth-native"
    config_dir="${XDG_CONFIG_HOME:-$HOME/.config}"
    unit_dir="$config_dir/systemd/user"
    if (( uninstall )); then
        remove_all "$purge"
        return
    fi

    # Where the files come from: beside this script, or the release.
    local here=""
    if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
        here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
    fi
    if [[ -z "$here" || ! ( -x "$here/bin/earth-native" || -f "$here/Cargo.toml" ) ]]; then
        fetch_release
        here="$release_dir"
    fi

    local binary
    if [[ -x "$here/bin/earth-native" ]]; then
        binary="$here/bin/earth-native"
    else
        command -v cargo >/dev/null || fail "building needs cargo (https://rustup.rs)"
        command -v glslc >/dev/null || fail "building needs glslc (package glslc or shaderc)"
        say "building"
        cargo build --release --locked --manifest-path "$here/Cargo.toml" --bin earth-native
        binary="$here/target/release/earth-native"
    fi
    "$binary" --version >/dev/null || fail "the program does not run on this system"
    check_vulkan

    say "installing $("$binary" --version) to $bin_dir"
    install -Dm755 "$binary" "$bin_dir/earth-native"
    mkdir -p "$data_dir/pipeline"
    cp "$here"/pipeline/*.py "$here/pipeline/requirements.txt" "$data_dir/pipeline/"

    # The small base set first: the wallpaper runs while the rest arrives.
    if [[ -z "$sets" ]]; then sets="$(choose_sets)"; fi
    if [[ "$sets" != none ]]; then "$bin_dir/earth-native" data get base; fi

    if (( weather )); then set_up_weather || weather=0; fi
    # Without the feed nothing is live: begin in the look that needs none.
    if (( ! weather )) && [[ ! -e "$data_dir/cloud-look" && ! -d "$data_dir/weather" ]]; then
        printf unreal >"$data_dir/cloud-look"
    fi
    if (( panel )); then install_panel "$here"; fi
    integrate "$here" "$weather" "$start"
    case "$sets" in
        full) "$bin_dir/earth-native" data get earth planets ;;
        light) "$bin_dir/earth-native" data get light ;;
    esac
    if [[ "$sets" != none ]] && (( start )); then restart_wallpaper; fi

    cat <<'EOF'

earth-native is installed.
  earth-native control        take the monitor: drag, scroll, C, Ctrl+←/→, Esc to leave
  earth-native body saturn    fly to another world
  earth-native clouds toggle  today's clouds, or the maximum-realism look
  earth-native --help         everything else
EOF
    case ":$PATH:" in *":$bin_dir:"*) ;; *) warn "$bin_dir is not on your PATH: call it as ~/.local/bin/earth-native" ;; esac
}

fetch_release() {
    local machine archive
    machine="$(uname -m)"
    case "$machine" in
        x86_64 | aarch64) ;;
        arm64) machine=aarch64 ;;
        *) fail "there is no ready-made program for $machine; build it from source: $repository" ;;
    esac
    # musl systems (Alpine, Void musl) have no glibc for the released program.
    if ! compgen -G "/lib*/ld-linux-*" >/dev/null && ! compgen -G "/usr/lib*/ld-linux-*" >/dev/null; then
        fail "the released program needs glibc, which this system lacks; build it from source: $repository"
    fi
    for tool in curl tar sha256sum; do
        command -v "$tool" >/dev/null || fail "$tool is needed: install it with your package manager"
    done
    archive="earth-native-linux-$machine.tar.gz"
    work_dir="$(mktemp -d)"
    trap 'rm -rf "$work_dir"' EXIT
    say "downloading earth-native for $machine"
    curl -fsSL --retry 3 -o "$work_dir/$archive" "$releases/$archive"
    curl -fsSL --retry 3 -o "$work_dir/SHA256SUMS" "$releases/SHA256SUMS"
    (cd "$work_dir" && grep " $archive\$" SHA256SUMS | sha256sum -c --quiet -) || fail "the download is damaged; try again"
    tar -xzf "$work_dir/$archive" -C "$work_dir"
    release_dir="$work_dir/earth-native-linux-$machine"
}

check_vulkan() {
    local libraries
    libraries="$(ldconfig -p 2>/dev/null || /sbin/ldconfig -p 2>/dev/null || true)"
    grep -q 'libvulkan\.so\.1' <<<"$libraries" && return
    local how="your distribution's Vulkan loader and GPU driver"
    if command -v pacman >/dev/null; then
        how="sudo pacman -S vulkan-icd-loader, and vulkan-radeon, vulkan-intel or nvidia-utils"
    elif command -v apt-get >/dev/null; then
        how="sudo apt install libvulkan1 mesa-vulkan-drivers"
    elif command -v dnf >/dev/null; then
        how="sudo dnf install vulkan-loader mesa-vulkan-drivers"
    elif command -v zypper >/dev/null; then
        how="sudo zypper install libvulkan1 and your GPU's libvulkan_* package"
    fi
    warn "Vulkan is missing. Install it: $how"
}

# What is there already decides; else the person, if there is a terminal.
choose_sets() {
    if [[ -f "$data_dir/vt/earth-day.earthvt" ]]; then
        if (( $(stat -c %s "$data_dir/vt/earth-day.earthvt") < 1000000000 )); then echo light; else echo full; fi
        return
    fi
    local answer=""
    if { : </dev/tty >/dev/tty; } 2>/dev/null; then
        {
            printf '\nWhich textures?\n'
            printf '  1  full    6 GB    the Earth at 0.3 km, every world at full resolution\n'
            printf '  2  light   0.7 GB  the Earth at 1.2 km, the other worlds at 4K\n'
            printf 'Either can replace the other later (earth-native data). [1] '
        } >/dev/tty
        read -r answer </dev/tty || answer=""
    fi
    if [[ "$answer" == 2 || "$answer" == light ]]; then echo light; else echo full; fi
}

set_up_weather() {
    local python="$data_dir/venv/bin/python"
    if ! command -v python3 >/dev/null; then
        warn "python3 is missing: without it there are no live clouds, aurora, ice and snow (install it and run this again)"
        return 1
    fi
    say "setting up the live weather feed (a private Python environment, 0.3 GB)"
    if [[ ! -x "$python" ]] && ! python3 -m venv "$data_dir/venv" >/dev/null 2>&1; then
        rm -rf "$data_dir/venv"
        warn "python3 cannot make a virtual environment (Debian and Ubuntu: sudo apt install python3-venv); going on without the live weather"
        return 1
    fi
    if ! "$python" -m pip install --quiet --disable-pip-version-check -r "$data_dir/pipeline/requirements.txt"; then
        warn "the weather feed's Python packages did not install; going on without the live weather"
        return 1
    fi
}

install_panel() {
    local target="$config_dir/quickshell/earth-control"
    if ! command -v qs >/dev/null && ! command -v quickshell >/dev/null; then
        warn "the panel needs Quickshell (https://quickshell.org), which is not installed"
    fi
    if [[ -e "$target" ]]; then
        rm -rf "$target.before"
        mv "$target" "$target.before"
        say "the panel that was there is kept as $target.before"
    fi
    mkdir -p "$(dirname "$target")"
    cp -R "$1/tools/earth-control" "$target"
    say "panel installed: start it with your session with  qs -c earth-control"
}

# The units assume ~/.local/share/earth-native (%h); point them at the data
# directory actually used when XDG_DATA_HOME says otherwise.
install_unit() {  # install_unit SOURCE
    local text escaped name="${1##*/}"
    text="$(<"$1")"
    if [[ "$data_dir" != "$HOME/.local/share/earth-native" ]]; then
        escaped="${data_dir//%/%%}"
        text="${text//"%h/.local/share/earth-native"/"$escaped"}"
        if [[ "$text" != *EARTH_NATIVE_DATA_DIR=* ]]; then
            text="${text/"[Service]"/"[Service]"$'\n'"Environment=EARTH_NATIVE_DATA_DIR=$escaped"}"
        fi
    fi
    printf '%s\n' "$text" >"$unit_dir/$name.tmp"
    chmod 644 "$unit_dir/$name.tmp"
    mv "$unit_dir/$name.tmp" "$unit_dir/$name"
}

integrate() {  # integrate HERE WEATHER START
    local here="$1" weather="$2" start="$3"
    if [[ "$data_dir" =~ [[:space:]\"\'\\] ]]; then
        warn "$data_dir has spaces or quotes, which systemd units cannot hold: start it yourself with  earth-native start"
        return
    fi
    mkdir -p "$unit_dir"
    install_unit "$here/packaging/earth-native.service"
    if (( weather )); then install_unit "$here/packaging/earth-native-weather.service"; fi
    if (( ! start )); then return; fi
    install -Dm644 "$here/packaging/earth-native.desktop" "$config_dir/autostart/earth-native.desktop"
    local session=0
    if command -v systemctl >/dev/null && systemctl --user daemon-reload 2>/dev/null; then
        systemctl --user enable --quiet earth-native.service
        if (( weather )); then
            systemctl --user enable --quiet earth-native-weather.service
            systemctl --user restart earth-native-weather.service
        fi
        if systemctl --user is-active --quiet graphical-session.target; then session=1; fi
    fi
    if (( session )); then
        systemctl --user restart earth-native.service
        say "started; it starts with your session from now on"
    elif [[ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]]; then
        "$bin_dir/earth-native" stop >/dev/null 2>&1 || true
        if "$bin_dir/earth-native" start >/dev/null; then say "started"; fi
        say "to start it with the session, add to your compositor's configuration:"
        printf '      Hyprland:  exec-once = earth-native start\n      Sway:      exec earth-native start\n'
    else
        say "it starts with your next graphical session"
    fi
}

restart_wallpaper() {
    "$bin_dir/earth-native" status >/dev/null 2>&1 || return 0
    if command -v systemctl >/dev/null && systemctl --user is-active --quiet earth-native.service 2>/dev/null; then
        systemctl --user restart earth-native.service
    else
        "$bin_dir/earth-native" restart >/dev/null
    fi
}

remove_all() {  # remove_all PURGE
    if command -v systemctl >/dev/null; then
        systemctl --user disable --now earth-native-weather.service earth-native.service 2>/dev/null || true
    fi
    "$bin_dir/earth-native" stop >/dev/null 2>&1 || true
    rm -f "$bin_dir/earth-native" "$unit_dir/earth-native.service" "$unit_dir/earth-native-weather.service" \
        "$config_dir/autostart/earth-native.desktop"
    if command -v systemctl >/dev/null; then systemctl --user daemon-reload 2>/dev/null || true; fi
    rm -rf "$data_dir/pipeline" "$data_dir/venv"
    if (( $1 )); then
        rm -rf "$data_dir" "${XDG_CACHE_HOME:-$HOME/.cache}/earth-native"
        echo "earth-native and its textures are removed."
    else
        echo "earth-native is removed. Its textures stay in $data_dir (--purge removes them)."
    fi
}

main "$@"
