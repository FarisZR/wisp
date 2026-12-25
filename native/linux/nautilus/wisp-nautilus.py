"""Nautilus context menu integration for Wisp."""

import gi

# Nautilus 43-49 ships Nautilus-4.0; Nautilus 50+ ships Nautilus-4.1.
for _ver in ("4.1", "4.0"):
    try:
        gi.require_version("Nautilus", _ver)
        break
    except ValueError:
        continue

from gi.repository import Gio, GLib, GObject, Nautilus

BUS_NAME = "io.github.fariszr.Wisp"
OBJECT_PATH = "/io/github/fariszr/Wisp"
IFACE_NAME = "io.github.fariszr.Wisp1"


class WispMenuProvider(GObject.GObject, Nautilus.MenuProvider):
    """Adds a Send menu item for paired Wisp devices without blocking Files."""

    def __init__(self):
        super().__init__()
        self._devices = []
        self._daemon_owner = None
        self._bus = None
        self._signal_id = 0
        self._cancellable = None
        self._watch_id = Gio.bus_watch_name(
            Gio.BusType.SESSION,
            BUS_NAME,
            Gio.BusNameWatcherFlags.NONE,
            self._on_name_appeared,
            self._on_name_vanished,
        )

    def _on_name_appeared(self, connection, _name, name_owner):
        self._clear_daemon()
        self._bus = connection
        self._daemon_owner = name_owner
        self._cancellable = Gio.Cancellable()
        self._signal_id = connection.signal_subscribe(
            name_owner,
            IFACE_NAME,
            "DevicesChanged",
            OBJECT_PATH,
            None,
            Gio.DBusSignalFlags.NONE,
            self._on_devices_changed,
        )
        self._refresh_devices()

    def _on_name_vanished(self, _connection, _name):
        self._clear_daemon()
        self._devices = []

    def _clear_daemon(self):
        if self._cancellable is not None:
            self._cancellable.cancel()
            self._cancellable = None
        if self._bus is not None and self._signal_id:
            self._bus.signal_unsubscribe(self._signal_id)
            self._signal_id = 0
        self._daemon_owner = None

    def _on_devices_changed(self, *_args):
        self._refresh_devices()

    def _refresh_devices(self):
        if self._bus is None or not self._daemon_owner:
            return
        cancellable = self._cancellable
        self._bus.call(
            self._daemon_owner,
            OBJECT_PATH,
            IFACE_NAME,
            "ListDevices",
            None,
            GLib.VariantType.new("(a(sssb))"),
            Gio.DBusCallFlags.NO_AUTO_START,
            -1,
            cancellable,
            self._on_devices_loaded,
        )

    def _on_devices_loaded(self, connection, result):
        try:
            reply = connection.call_finish(result)
        except GLib.Error:
            return
        rows = reply.unpack()[0]
        self._devices = [(dev_id, name) for dev_id, name, _kind, _connected in rows]

    def _send(self, device_id, uris):
        if self._bus is None or not self._daemon_owner or not uris:
            return
        self._bus.call(
            self._daemon_owner,
            OBJECT_PATH,
            IFACE_NAME,
            "Send",
            GLib.Variant("(sas)", (device_id, uris)),
            GLib.VariantType.new("(s)"),
            Gio.DBusCallFlags.NO_AUTO_START,
            -1,
            None,
            self._on_send_finished,
        )

    def _on_send_finished(self, connection, result):
        try:
            connection.call_finish(result)
        except GLib.Error as err:
            GLib.log_default_handler(
                "Wisp",
                GLib.LogLevelFlags.LEVEL_WARNING,
                f"Send failed: {err.message}",
                None,
            )

    def _local_uris(self, files):
        if not files:
            return None
        uris = []
        for file_info in files:
            if file_info.get_uri_scheme() != "file":
                return None
            location = file_info.get_location()
            if location is None or location.get_path() is None:
                return None
            uris.append(file_info.get_uri())
        return uris

    def get_file_items(self, files):
        if not self._daemon_owner or not self._devices:
            return []

        uris = self._local_uris(files)
        if not uris:
            return []

        if len(self._devices) == 1:
            dev_id, name = self._devices[0]
            item = Nautilus.MenuItem(
                name="Wisp::SendSingle",
                label=f"Send to {name}",
                tip=f"Send selected items to {name}",
            )
            item.connect("activate", self._on_activate, dev_id, uris)
            return [item]

        top = Nautilus.MenuItem(
            name="Wisp::SendSubmenu",
            label="Send to device",
            tip="Send selected items to a paired device",
        )
        submenu = Nautilus.Menu()
        top.set_submenu(submenu)
        for dev_id, name in self._devices:
            child = Nautilus.MenuItem(
                name=f"Wisp::Send::{dev_id}",
                label=name,
                tip=f"Send selected items to {name}",
            )
            child.connect("activate", self._on_activate, dev_id, uris)
            submenu.append_item(child)
        return [top]

    def get_background_items(self, _current_folder):
        return []

    def _on_activate(self, _menu_item, device_id, uris):
        self._send(device_id, uris)
