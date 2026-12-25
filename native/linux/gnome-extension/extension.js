import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import * as QuickSettings from 'resource:///org/gnome/shell/ui/quickSettings.js';

const BUS_NAME = 'io.github.fariszr.Wisp';
const OBJECT_PATH = '/io/github/fariszr/Wisp';
const IFACE_NAME = 'io.github.fariszr.Wisp1';
const DESKTOP_ID = 'io.github.fariszr.Wisp.desktop';

const PORTAL_BUS = 'org.freedesktop.portal.Desktop';
const PORTAL_PATH = '/org/freedesktop/portal/desktop';
const PORTAL_FILE_CHOOSER = 'org.freedesktop.portal.FileChooser';
const PORTAL_REQUEST = 'org.freedesktop.portal.Request';

function deviceIconName(kind) {
    switch (kind) {
    case 'phone':
        return 'phone-symbolic';
    case 'tablet':
        return 'tablet-symbolic';
    case 'desktop':
        return 'video-display-symbolic';
    default:
        return 'computer-symbolic';
    }
}

function isRunningPhase(phase) {
    return phase === 'connecting' || phase === 'waiting' || phase === 'active';
}

function isActivePhase(phase) {
    return phase === 'connecting' || phase === 'active';
}

function devicesKey(devices) {
    return JSON.stringify(devices.map(d => [d.id, d.name, d.kind, d.connected]));
}

function unpackTransfer(variant) {
    const dict = variant.recursiveUnpack();
    return {
        id: dict.id ?? '',
        device: dict.device ?? '',
        deviceName: dict['device-name'] ?? '',
        incoming: Boolean(dict.incoming),
        phase: dict.phase ?? '',
        title: dict.title ?? '',
        done: Number(dict.done ?? 0),
        total: Number(dict.total ?? 0),
    };
}

function transferPercent(t) {
    if (t.total <= 0)
        return 0;
    return Math.min(100, Math.max(0, Math.round((t.done / t.total) * 100)));
}

function formatTransferSubtitle(t) {
    if (t.phase === 'connecting')
        return `Connecting to ${t.deviceName}`;
    if (t.phase === 'waiting')
        return `Waiting for ${t.deviceName}`;
    if (t.total > 0)
        return `${t.title} · ${transferPercent(t)}%`;
    return t.incoming ? `From ${t.deviceName}` : `To ${t.deviceName}`;
}

function formatTransferMeta(t) {
    if (t.phase === 'connecting')
        return `Connecting to ${t.deviceName}`;
    if (t.phase === 'waiting')
        return `Waiting for ${t.deviceName}`;
    const dir = t.incoming ? `From ${t.deviceName}` : `To ${t.deviceName}`;
    if (t.total > 0)
        return `${dir} · ${transferPercent(t)}%`;
    return dir;
}

const WispTransferItem = GObject.registerClass(
class WispTransferItem extends PopupMenu.PopupBaseMenuItem {
    _init(transfer, onCancel) {
        super._init({
            reactive: true,
            activate: false,
            hover: false,
            can_focus: false,
            style_class: 'wisp-transfer-item',
        });

        this._transferId = transfer.id;

        const box = new St.BoxLayout({
            orientation: Clutter.Orientation.VERTICAL,
            x_expand: true,
            style_class: 'wisp-transfer-box',
        });

        this._titleLabel = new St.Label({
            x_align: Clutter.ActorAlign.START,
        });
        this._metaLabel = new St.Label({
            x_align: Clutter.ActorAlign.START,
            style_class: 'wisp-transfer-meta',
        });

        this._track = new St.Bin({
            style_class: 'wisp-progress-track',
            x_expand: true,
            x_align: Clutter.ActorAlign.FILL,
        });
        this._fill = new St.Widget({
            style_class: 'wisp-progress-fill',
            x_align: Clutter.ActorAlign.START,
        });
        this._track.set_child(this._fill);

        box.add_child(this._titleLabel);
        box.add_child(this._metaLabel);
        box.add_child(this._track);
        this.add_child(box);

        const cancelBtn = new St.Button({
            style_class: 'wisp-cancel-button icon-button',
            can_focus: true,
            y_align: Clutter.ActorAlign.CENTER,
            accessible_name: `Cancel ${transfer.title || 'transfer'}`,
            child: new St.Icon({
                icon_name: 'process-stop-symbolic',
                icon_size: 16,
            }),
        });
        cancelBtn.connect('clicked', () => onCancel(this._transferId));
        this.add_child(cancelBtn);

        this._trackNotifyId = this._track.connect('notify::allocation', () => {
            this._syncBarWidth();
        });
        this._fraction = 0;

        this.update(transfer);
    }

    update(transfer) {
        this._titleLabel.text = transfer.title || 'Transfer';
        this._metaLabel.text = formatTransferMeta(transfer);

        const showBar = transfer.phase === 'active' && transfer.total > 0;
        this._track.visible = showBar;
        this._fraction = showBar
            ? Math.min(1, Math.max(0, transfer.done / transfer.total))
            : 0;
        this._syncBarWidth();
    }

    _syncBarWidth() {
        if (!this._track || !this._fill || !this._track.visible || !this._track.mapped)
            return;
        const width = this._track.width;
        if (width > 0)
            this._fill.width = Math.round(width * this._fraction);
    }

    destroy() {
        if (this._track && this._trackNotifyId) {
            this._track.disconnect(this._trackNotifyId);
            this._trackNotifyId = 0;
        }
        super.destroy();
    }
});

const WispQuickToggle = GObject.registerClass(
class WispQuickToggle extends QuickSettings.QuickMenuToggle {
    _init(gicon, callbacks) {
        super._init({
            title: 'Wisp',
            gicon,
            toggleMode: false,
            visible: false,
        });

        this._callbacks = callbacks;
        this._devices = [];
        this._devicesKey = null;
        this._runningTransfers = [];
        this._transferItems = new Map();

        this.connect('clicked', () => this.menu.open());
        this.menu.setHeader(gicon, 'Wisp');
        this.menu.connect('open-state-changed', (_menu, isOpen) => {
            if (isOpen)
                this._callbacks?.onMenuOpened?.();
        });

        this._transferSection = new PopupMenu.PopupMenuSection();
        this.menu.addMenuItem(this._transferSection);

        this._transferSeparator = new PopupMenu.PopupSeparatorMenuItem();
        this._transferSeparator.visible = false;
        this.menu.addMenuItem(this._transferSeparator);

        this._deviceSection = new PopupMenu.PopupMenuSection();
        this.menu.addMenuItem(this._deviceSection);

        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());

        const addItem = new PopupMenu.PopupImageMenuItem('Add device', 'list-add-symbolic');
        addItem.connect('activate', () => {
            Main.panel.statusArea.quickSettings?.menu.close();
            this._callbacks.onAddDevice();
        });
        this.menu.addMenuItem(addItem);
    }

    setDaemonPresent(present) {
        this.visible = present;
        if (!present) {
            this.checked = false;
            this.subtitle = null;
            this._devices = [];
            this._devicesKey = null;
            this._runningTransfers = [];
            this._clearTransfers();
            this._deviceSection.removeAll();
        }
    }

    updateDevices(devices) {
        this._devices = devices;
        const key = devicesKey(devices);
        if (key !== this._devicesKey) {
            this._devicesKey = key;
            this._rebuildDevices(devices);
        }
        this._syncSubtitle();
    }

    updateTransfers(runningTransfers) {
        this._runningTransfers = runningTransfers;
        this._updateTransfers(runningTransfers);
        this._syncSubtitle();
    }

    _syncSubtitle() {
        const active = this._runningTransfers.find(t => isActivePhase(t.phase));
        const running = active ?? this._runningTransfers[0] ?? null;

        this.checked = Boolean(active);

        if (running) {
            this.subtitle = formatTransferSubtitle(running);
        } else if (this._devices.length === 0) {
            this.subtitle = 'No devices';
        } else if (this._devices.length === 1) {
            this.subtitle = this._devices[0].name;
        } else {
            this.subtitle = `${this._devices.length} devices`;
        }
    }

    _rebuildDevices(devices) {
        this._deviceSection.removeAll();

        if (devices.length === 0) {
            const empty = new PopupMenu.PopupMenuItem('No devices paired', {
                reactive: false,
                can_focus: false,
            });
            this._deviceSection.addMenuItem(empty);
            return;
        }

        for (const device of devices) {
            const item = new PopupMenu.PopupImageMenuItem(
                device.name,
                deviceIconName(device.kind)
            );
            if (device.connected) {
                item.label.x_expand = true;
                const status = new St.Label({
                    text: 'Connected',
                    style_class: 'wisp-device-status',
                    y_align: Clutter.ActorAlign.CENTER,
                });
                item.add_child(status);
            }
            item.connect('activate', () => {
                Main.panel.statusArea.quickSettings?.menu.close();
                this._callbacks.onDeviceClicked(device);
            });
            this._deviceSection.addMenuItem(item);
        }
    }

    _updateTransfers(runningTransfers) {
        const nextIds = new Set(runningTransfers.map(t => t.id));

        for (const [id, item] of this._transferItems) {
            if (!nextIds.has(id)) {
                item.destroy();
                this._transferItems.delete(id);
            }
        }

        for (const transfer of runningTransfers) {
            const existing = this._transferItems.get(transfer.id);
            if (existing) {
                existing.update(transfer);
            } else {
                const item = new WispTransferItem(transfer, id => {
                    this._callbacks.onCancelTransfer(id);
                });
                this._transferSection.addMenuItem(item);
                this._transferItems.set(transfer.id, item);
            }
        }

        this._transferSeparator.visible = runningTransfers.length > 0;
    }

    _clearTransfers() {
        for (const item of this._transferItems.values())
            item.destroy();
        this._transferItems.clear();
        this._transferSeparator.visible = false;
    }

    destroy() {
        this._clearTransfers();
        this._callbacks = null;
        super.destroy();
    }
});

const WispIndicator = GObject.registerClass(
class WispIndicator extends QuickSettings.SystemIndicator {
    _init(gicon, callbacks) {
        super._init();

        this._panelIcon = this._addIndicator();
        this._panelIcon.gicon = gicon;
        this._panelIcon.visible = false;

        this.toggle = new WispQuickToggle(gicon, callbacks);
        this.quickSettingsItems.push(this.toggle);
    }

    setTransferActive(active) {
        if (this._panelIcon)
            this._panelIcon.visible = active;
    }

    destroy() {
        this.quickSettingsItems.forEach(item => item.destroy());
        this.quickSettingsItems = [];
        this.toggle = null;
        this._panelIcon = null;
        super.destroy();
    }
});

export default class WispExtension extends Extension {
    enable() {
        this._devices = [];
        this._transfers = new Map();
        this._daemonOwner = null;
        this._daemonCancellable = null;
        this._signalIds = [];
        this._portalSubIds = new Set();
        this._portalCancellable = new Gio.Cancellable();
        this._portalSeq = 0;

        const iconFile = this.dir
            .get_child('icons')
            .get_child('io.github.fariszr.Wisp-symbolic.svg');
        const gicon = Gio.FileIcon.new(iconFile);

        this._indicator = new WispIndicator(gicon, {
            onDeviceClicked: device => this._chooseAndSend(device),
            onCancelTransfer: id => this._cancelTransfer(id),
            onAddDevice: () => this._launchPairWindow(),
            onMenuOpened: () => this._refreshTransfers(),
        });
        Main.panel.statusArea.quickSettings.addExternalIndicator(this._indicator);

        this._watchId = Gio.bus_watch_name(
            Gio.BusType.SESSION,
            BUS_NAME,
            Gio.BusNameWatcherFlags.NONE,
            (_conn, _name, owner) => this._onDaemonAppeared(owner),
            () => this._onDaemonVanished()
        );
    }

    disable() {
        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = 0;
        }

        this._disconnectDaemon();

        if (this._portalCancellable) {
            this._portalCancellable.cancel();
            this._portalCancellable = null;
        }

        for (const subId of this._portalSubIds)
            Gio.DBus.session.signal_unsubscribe(subId);
        this._portalSubIds.clear();

        if (this._indicator) {
            this._indicator.destroy();
            this._indicator = null;
        }

        this._devices = null;
        this._transfers = null;
    }

    _onDaemonAppeared(owner) {
        this._disconnectDaemon();
        this._daemonOwner = owner;
        this._daemonCancellable = new Gio.Cancellable();

        const sub = (member, cb) => Gio.DBus.session.signal_subscribe(
            owner,
            IFACE_NAME,
            member,
            OBJECT_PATH,
            null,
            Gio.DBusSignalFlags.NONE,
            cb
        );

        this._signalIds.push(
            sub('DevicesChanged', () => this._refreshDevices()),
            sub('TransferChanged', (_conn, _sender, _path, _iface, _sig, params) => {
                this._onTransferChanged(params);
            }),
            sub('CopyRequested', (_conn, _sender, _path, _iface, _sig, params) => {
                const [text] = params.deepUnpack();
                if (typeof text === 'string' && text.length > 0) {
                    St.Clipboard.get_default().set_text(
                        St.ClipboardType.CLIPBOARD,
                        text
                    );
                }
            })
        );

        this._indicator?.toggle?.setDaemonPresent(true);
        this._refreshDevices();
        this._refreshTransfers();
    }

    _onDaemonVanished() {
        this._disconnectDaemon();
        this._devices = [];
        this._transfers?.clear();
        this._indicator?.setTransferActive(false);
        this._indicator?.toggle?.setDaemonPresent(false);
    }

    _disconnectDaemon() {
        if (this._daemonCancellable) {
            this._daemonCancellable.cancel();
            this._daemonCancellable = null;
        }
        for (const id of this._signalIds)
            Gio.DBus.session.signal_unsubscribe(id);
        this._signalIds = [];
        this._daemonOwner = null;
    }

    _callDaemon(method, params, replyType, onSuccess) {
        if (!this._daemonOwner)
            return;
        const cancellable = this._daemonCancellable;
        Gio.DBus.session.call(
            this._daemonOwner,
            OBJECT_PATH,
            IFACE_NAME,
            method,
            params,
            replyType,
            Gio.DBusCallFlags.NO_AUTO_START,
            -1,
            cancellable,
            (conn, res) => {
                try {
                    const reply = conn.call_finish(res);
                    if (onSuccess && !cancellable?.is_cancelled())
                        onSuccess(reply);
                } catch (err) {
                    if (!err.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                        console.error(`Wisp: ${method} failed: ${err.message}`);
                }
            }
        );
    }

    _refreshDevices() {
        this._callDaemon(
            'ListDevices',
            null,
            new GLib.VariantType('(a(sssb))'),
            reply => {
                const [rows] = reply.deepUnpack();
                this._devices = rows.map(([id, name, kind, connected]) => ({
                    id,
                    name,
                    kind,
                    connected,
                }));
                this._syncDevices();
            }
        );
    }

    _refreshTransfers() {
        this._callDaemon(
            'ListTransfers',
            null,
            new GLib.VariantType('(aa{sv})'),
            reply => {
                this._transfers.clear();
                const list = reply.get_child_value(0);
                const count = list.n_children();
                for (let i = 0; i < count; i++) {
                    const t = unpackTransfer(list.get_child_value(i));
                    if (t.id && isRunningPhase(t.phase))
                        this._transfers.set(t.id, t);
                }
                this._syncTransfers();
            }
        );
    }

    _onTransferChanged(params) {
        const t = unpackTransfer(params.get_child_value(0));
        if (!t.id)
            return;
        if (isRunningPhase(t.phase))
            this._transfers.set(t.id, t);
        else
            this._transfers.delete(t.id);
        this._syncTransfers();
    }

    _syncDevices() {
        this._indicator?.toggle?.updateDevices(this._devices);
    }

    _syncTransfers() {
        if (!this._indicator?.toggle)
            return;
        const running = Array.from(this._transfers.values());
        const hasActive = running.some(t => isActivePhase(t.phase));
        this._indicator.setTransferActive(hasActive);
        this._indicator.toggle.updateTransfers(running);
    }

    _cancelTransfer(transferId) {
        this._callDaemon(
            'Cancel',
            new GLib.Variant('(s)', [transferId]),
            null,
            null
        );
    }

    _sendFiles(deviceId, uris) {
        if (!uris.length)
            return;
        this._callDaemon(
            'Send',
            new GLib.Variant('(sas)', [deviceId, uris]),
            new GLib.VariantType('(s)'),
            () => this._refreshTransfers()
        );
    }

    _chooseAndSend(device) {
        const bus = Gio.DBus.session;
        const uniqueName = bus.get_unique_name();
        if (!uniqueName)
            return;

        this._portalSeq += 1;
        const token = `wisp_${GLib.get_monotonic_time()}_${this._portalSeq}`;
        const sender = uniqueName.slice(1).replace(/\./g, '_');
        const expectedPath = `/org/freedesktop/portal/desktop/request/${sender}/${token}`;

        let subId = 0;
        const unsubscribe = () => {
            if (subId) {
                bus.signal_unsubscribe(subId);
                this._portalSubIds.delete(subId);
                subId = 0;
            }
        };

        const subscribePath = path => {
            subId = bus.signal_subscribe(
                PORTAL_BUS,
                PORTAL_REQUEST,
                'Response',
                path,
                null,
                Gio.DBusSignalFlags.NONE,
                (_conn, _sender, _objPath, _iface, _sig, params) => {
                    unsubscribe();
                    const response = params.get_child_value(0).get_uint32();
                    if (response !== 0)
                        return;
                    const results = params.get_child_value(1).recursiveUnpack();
                    const uris = Array.isArray(results.uris) ? results.uris : [];
                    if (uris.length > 0)
                        this._sendFiles(device.id, uris);
                }
            );
            this._portalSubIds.add(subId);
        };

        // Subscribe before OpenFile so a fast portal reply cannot race us.
        subscribePath(expectedPath);

        const options = {
            handle_token: new GLib.Variant('s', token),
            multiple: new GLib.Variant('b', true),
            accept_label: new GLib.Variant('s', 'Send'),
        };

        const cancellable = this._portalCancellable;
        bus.call(
            PORTAL_BUS,
            PORTAL_PATH,
            PORTAL_FILE_CHOOSER,
            'OpenFile',
            new GLib.Variant('(ssa{sv})', ['', `Send to ${device.name}`, options]),
            new GLib.VariantType('(o)'),
            Gio.DBusCallFlags.NONE,
            -1,
            cancellable,
            (conn, res) => {
                try {
                    const reply = conn.call_finish(res);
                    const [handlePath] = reply.deepUnpack();
                    if (handlePath && handlePath !== expectedPath && subId) {
                        unsubscribe();
                        subscribePath(handlePath);
                    }
                } catch (err) {
                    unsubscribe();
                    if (!err.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                        console.error(`Wisp: file chooser failed: ${err.message}`);
                }
            }
        );
    }

    _launchPairWindow() {
        let executable = 'wisp-app';
        try {
            const appInfo = Gio.DesktopAppInfo.new(DESKTOP_ID);
            const path = appInfo?.get_executable();
            if (path)
                executable = path;
        } catch {
            // Fall back to PATH lookup.
        }

        try {
            Gio.Subprocess.new([executable, '--pair'], Gio.SubprocessFlags.NONE);
        } catch (err) {
            console.error(`Wisp: could not start ${executable}: ${err.message}`);
        }
    }
}
