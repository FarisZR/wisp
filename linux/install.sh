#!/bin/sh
set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
NATIVE_DIR=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)

BIN_DIR="${HOME}/.local/bin"
DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"
CONFIG_HOME="${XDG_CONFIG_HOME:-${HOME}/.config}"

EXT_UUID="wisp@fariszr.github.io"
APP_ID="io.github.fariszr.Wisp"

APP_DATA_DIR="${DATA_HOME}/wisp-app"
DESKTOP_DST="${DATA_HOME}/applications/${APP_ID}.desktop"
METAINFO_DST="${DATA_HOME}/metainfo/${APP_ID}.metainfo.xml"
ICON_FULL_DST="${DATA_HOME}/icons/hicolor/scalable/apps/${APP_ID}.svg"
ICON_SYMB_DST="${DATA_HOME}/icons/hicolor/symbolic/apps/${APP_ID}-symbolic.svg"
DBUS_SVC_DST="${DATA_HOME}/dbus-1/services/${APP_ID}.service"
SYSTEMD_DST="${CONFIG_HOME}/systemd/user/wisp.service"
EXT_DST="${DATA_HOME}/gnome-shell/extensions/${EXT_UUID}"
NAUTILUS_DST="${DATA_HOME}/nautilus-python/extensions/wisp-nautilus.py"

usage() {
    cat <<EOF
Usage: $(basename "$0") [--binary PATH | PATH]
       $(basename "$0") --uninstall

Install or remove Wisp desktop integration for the current user in ~/.local.
EOF
}

escape_sed() {
    printf '%s' "$1" | sed 's/[&|\\]/\\&/g'
}

has_nautilus_python() {
    for p in \
        /usr/lib/nautilus/extensions-4/libnautilus-python.so \
        /usr/lib64/nautilus/extensions-4/libnautilus-python.so \
        /usr/lib/*/nautilus/extensions-4/libnautilus-python.so \
        /usr/local/lib/nautilus/extensions-4/libnautilus-python.so \
        /usr/local/lib64/nautilus/extensions-4/libnautilus-python.so
    do
        if [ -f "$p" ]; then
            return 0
        fi
    done
    return 1
}

nautilus_python_package() {
    distro=""
    like=""
    if [ -r /etc/os-release ]; then
        distro=$(sed -n 's/^ID=//p' /etc/os-release | tr -d '"' | head -n 1)
        like=$(sed -n 's/^ID_LIKE=//p' /etc/os-release | tr -d '"' | head -n 1)
    fi
    case " $distro $like " in
        *" fedora "*|*" rhel "*|*" centos "*) printf '%s' "nautilus-python" ;;
        *" debian "*|*" ubuntu "*) printf '%s' "python3-nautilus" ;;
        *" arch "*) printf '%s' "python-nautilus" ;;
        *" suse "*) printf '%s' "nautilus-extension-python" ;;
        *) printf '%s' "nautilus-python" ;;
    esac
}

refresh_caches() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "${DATA_HOME}/applications" >/dev/null 2>&1 || true
    fi
    if command -v gtk4-update-icon-cache >/dev/null 2>&1; then
        gtk4-update-icon-cache -q -t -f "${DATA_HOME}/icons/hicolor" >/dev/null 2>&1 || true
    elif command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t -f "${DATA_HOME}/icons/hicolor" >/dev/null 2>&1 || true
    fi
}

do_uninstall() {
    if command -v systemctl >/dev/null 2>&1; then
        systemctl --user disable --now wisp.service >/dev/null 2>&1 || true
    fi
    if command -v gnome-extensions >/dev/null 2>&1; then
        gnome-extensions disable "${EXT_UUID}" >/dev/null 2>&1 || true
    fi

    rm -f \
        "${BIN_DIR}/wisp" \
        "${BIN_DIR}/wisp-app" \
        "${DESKTOP_DST}" \
        "${METAINFO_DST}" \
        "${ICON_FULL_DST}" \
        "${ICON_SYMB_DST}" \
        "${DBUS_SVC_DST}" \
        "${SYSTEMD_DST}" \
        "${NAUTILUS_DST}"

    rm -rf "${APP_DATA_DIR}" "${EXT_DST}"

    if command -v systemctl >/dev/null 2>&1; then
        systemctl --user daemon-reload >/dev/null 2>&1 || true
    fi

    refresh_caches
    printf 'Removed Wisp. Your paired devices and keys in %s/wisp were kept.\n' "${DATA_HOME}"
}

do_install() {
    bin_path="$1"

    if [ -z "$bin_path" ]; then
        if ! command -v cargo >/dev/null 2>&1; then
            printf 'cargo not found; pass the path to a built wisp binary.\n' >&2
            exit 1
        fi
        (cd "$NATIVE_DIR" && cargo build --release -p wisp)
        bin_path="${NATIVE_DIR}/target/release/wisp"
    fi

    if [ ! -x "$bin_path" ]; then
        printf 'Binary not found or not executable: %s\n' "$bin_path" >&2
        exit 1
    fi

    mkdir -p \
        "${BIN_DIR}" \
        "${APP_DATA_DIR}" \
        "${DATA_HOME}/applications" \
        "${DATA_HOME}/metainfo" \
        "${DATA_HOME}/icons/hicolor/scalable/apps" \
        "${DATA_HOME}/icons/hicolor/symbolic/apps" \
        "${DATA_HOME}/dbus-1/services" \
        "${CONFIG_HOME}/systemd/user" \
        "${EXT_DST}/icons" \
        "${DATA_HOME}/nautilus-python/extensions"

    install -m 755 "$bin_path" "${BIN_DIR}/wisp"
    install -m 755 "${SCRIPT_DIR}/app/wisp-app" "${BIN_DIR}/wisp-app"
    for js in main.js bus.js window.js qr.js; do
        install -m 644 "${SCRIPT_DIR}/app/${js}" "${APP_DATA_DIR}/${js}"
    done

    bin_esc=$(escape_sed "${BIN_DIR}")
    sed "s|^Exec=wisp-app|Exec=${bin_esc}/wisp-app|" \
        "${SCRIPT_DIR}/data/${APP_ID}.desktop" > "${DESKTOP_DST}"
    chmod 644 "${DESKTOP_DST}"

    install -m 644 "${SCRIPT_DIR}/data/${APP_ID}.metainfo.xml" "${METAINFO_DST}"
    install -m 644 "${SCRIPT_DIR}/data/icons/hicolor/scalable/apps/${APP_ID}.svg" "${ICON_FULL_DST}"
    install -m 644 "${SCRIPT_DIR}/data/icons/hicolor/symbolic/apps/${APP_ID}-symbolic.svg" "${ICON_SYMB_DST}"

    sed "s|/usr/bin/wisp|${bin_esc}/wisp|g" \
        "${SCRIPT_DIR}/data/${APP_ID}.service" > "${DBUS_SVC_DST}"
    chmod 644 "${DBUS_SVC_DST}"

    sed "s|/usr/bin/wisp|${bin_esc}/wisp|g" \
        "${SCRIPT_DIR}/data/wisp.service" > "${SYSTEMD_DST}"
    chmod 644 "${SYSTEMD_DST}"

    install -m 644 "${SCRIPT_DIR}/gnome-extension/metadata.json" "${EXT_DST}/metadata.json"
    install -m 644 "${SCRIPT_DIR}/gnome-extension/extension.js" "${EXT_DST}/extension.js"
    install -m 644 "${SCRIPT_DIR}/gnome-extension/stylesheet.css" "${EXT_DST}/stylesheet.css"
    install -m 644 "${SCRIPT_DIR}/gnome-extension/icons/${APP_ID}-symbolic.svg" \
        "${EXT_DST}/icons/${APP_ID}-symbolic.svg"

    install -m 644 "${SCRIPT_DIR}/nautilus/wisp-nautilus.py" "${NAUTILUS_DST}"

    refresh_caches

    if command -v xdg-mime >/dev/null 2>&1; then
        xdg-mime default "${APP_ID}.desktop" x-scheme-handler/wisp >/dev/null 2>&1 || true
    fi

    if command -v systemctl >/dev/null 2>&1; then
        systemctl --user daemon-reload >/dev/null 2>&1 || true
        if ! systemctl --user enable --now wisp.service >/dev/null 2>&1; then
            systemctl --user enable wisp.service >/dev/null 2>&1 || true
        fi
    fi

    if command -v gnome-extensions >/dev/null 2>&1; then
        gnome-extensions enable "${EXT_UUID}" >/dev/null 2>&1 || true
    fi

    printf 'Installed Wisp. Log out and back in once to load the GNOME Shell extension.\n'
    if ! has_nautilus_python; then
        pkg=$(nautilus_python_package)
        printf 'For the Files context menu, install %s and restart Files.\n' "$pkg"
    fi
}

MODE="install"
BINARY=""

while [ $# -gt 0 ]; do
    case "$1" in
        --uninstall)
            MODE="uninstall"
            shift
            ;;
        --binary|-b)
            [ $# -ge 2 ] || { usage >&2; exit 1; }
            BINARY="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        -*)
            printf 'Unknown option: %s\n' "$1" >&2
            usage >&2
            exit 1
            ;;
        *)
            if [ -n "$BINARY" ]; then
                usage >&2
                exit 1
            fi
            BINARY="$1"
            shift
            ;;
    esac
done

if [ "$MODE" = "uninstall" ]; then
    do_uninstall
else
    do_install "$BINARY"
fi
