import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const BUS_NAME = 'io.github.fariszr.Wisp';
export const OBJECT_PATH = '/io/github/fariszr/Wisp';
export const IFACE_NAME = 'io.github.fariszr.Wisp1';
const PROPS_IFACE = 'org.freedesktop.DBus.Properties';

export function cleanBusError(err) {
    if (!err)
        return 'Something went wrong';
    if (Gio.DBusError.is_remote_error(err)) {
        const stripped = Gio.DBusError.strip_remote_error(err.message);
        if (stripped)
            return stripped;
    }
    return err.message || 'Something went wrong';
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
        text: dict.text ?? '',
        done: Number(dict.done ?? 0),
        total: Number(dict.total ?? 0),
        direct: Boolean(dict.direct),
        saved: Array.isArray(dict.saved) ? dict.saved : [],
        error: dict.error ?? '',
    };
}

export class WispClient {
    constructor(handlers) {
        this._handlers = handlers;
        this._bus = Gio.DBus.session;
        this._signalIds = [];
        this._watchId = 0;
        this._daemonOwner = null;
    }

    start() {
        this._signalIds.push(
            this._bus.signal_subscribe(
                BUS_NAME,
                IFACE_NAME,
                'DevicesChanged',
                OBJECT_PATH,
                null,
                Gio.DBusSignalFlags.NONE,
                () => this._handlers.onDevicesChanged?.()
            ),
            this._bus.signal_subscribe(
                BUS_NAME,
                IFACE_NAME,
                'Paired',
                OBJECT_PATH,
                null,
                Gio.DBusSignalFlags.NONE,
                (_conn, _sender, _path, _iface, _sig, params) => {
                    const [name] = params.deepUnpack();
                    this._handlers.onPaired?.(name);
                }
            ),
            this._bus.signal_subscribe(
                BUS_NAME,
                IFACE_NAME,
                'TransferChanged',
                OBJECT_PATH,
                null,
                Gio.DBusSignalFlags.NONE,
                (_conn, _sender, _path, _iface, _sig, params) => {
                    this._handlers.onTransferChanged?.(
                        unpackTransfer(params.get_child_value(0))
                    );
                }
            ),
            this._bus.signal_subscribe(
                BUS_NAME,
                PROPS_IFACE,
                'PropertiesChanged',
                OBJECT_PATH,
                IFACE_NAME,
                Gio.DBusSignalFlags.NONE,
                (_conn, _sender, _path, _iface, _sig, params) => {
                    const changed = params.get_child_value(1).recursiveUnpack();
                    this._handlers.onPropertiesChanged?.({
                        deviceName: changed.DeviceName,
                        downloadFolder: changed.DownloadFolder,
                    });
                }
            )
        );

        this._watchId = Gio.bus_watch_name(
            Gio.BusType.SESSION,
            BUS_NAME,
            Gio.BusNameWatcherFlags.NONE,
            (_conn, _name, owner) => {
                this._daemonOwner = owner;
                this._handlers.onDaemonAppeared?.();
            },
            () => {
                this._daemonOwner = null;
                this._handlers.onDaemonVanished?.();
            }
        );
    }

    destroy() {
        if (this._watchId) {
            Gio.bus_unwatch_name(this._watchId);
            this._watchId = 0;
        }
        for (const id of this._signalIds)
            this._bus.signal_unsubscribe(id);
        this._signalIds = [];
        this._handlers = {};
    }

    _call(iface, method, params, replyType, timeoutMs = -1) {
        return new Promise((resolve, reject) => {
            this._bus.call(
                BUS_NAME,
                OBJECT_PATH,
                iface,
                method,
                params,
                replyType,
                Gio.DBusCallFlags.NONE,
                timeoutMs,
                null,
                (conn, res) => {
                    try {
                        resolve(conn.call_finish(res));
                    } catch (err) {
                        reject(err);
                    }
                }
            );
        });
    }

    async listDevices() {
        const reply = await this._call(
            IFACE_NAME,
            'ListDevices',
            null,
            new GLib.VariantType('(a(sssb))')
        );
        const [rows] = reply.deepUnpack();
        return rows.map(([id, name, kind, connected]) => ({
            id,
            name,
            kind,
            connected,
        }));
    }

    async listTransfers() {
        const reply = await this._call(
            IFACE_NAME,
            'ListTransfers',
            null,
            new GLib.VariantType('(aa{sv})')
        );
        const list = reply.get_child_value(0);
        const out = [];
        for (let i = 0; i < list.n_children(); i++)
            out.push(unpackTransfer(list.get_child_value(i)));
        return out;
    }

    async send(deviceId, files) {
        const reply = await this._call(
            IFACE_NAME,
            'Send',
            new GLib.Variant('(sas)', [deviceId, files]),
            new GLib.VariantType('(s)')
        );
        return reply.deepUnpack()[0];
    }

    async sendText(deviceId, text) {
        const reply = await this._call(
            IFACE_NAME,
            'SendText',
            new GLib.Variant('(ss)', [deviceId, text]),
            new GLib.VariantType('(s)')
        );
        return reply.deepUnpack()[0];
    }

    async cancel(transferId) {
        await this._call(
            IFACE_NAME,
            'Cancel',
            new GLib.Variant('(s)', [transferId]),
            null
        );
    }

    async clearFinished() {
        await this._call(IFACE_NAME, 'ClearFinished', null, null);
    }

    async startPairing() {
        const reply = await this._call(
            IFACE_NAME,
            'StartPairing',
            null,
            new GLib.VariantType('(suay)')
        );
        const link = reply.get_child_value(0).get_string()[0];
        const width = reply.get_child_value(1).get_uint32();
        const modules = reply.get_child_value(2).get_data_as_bytes().toArray();
        return {link, width, modules};
    }

    async stopPairing() {
        await this._call(IFACE_NAME, 'StopPairing', null, null);
    }

    async pair(link) {
        // Pairing can wait up to 28s for QUIC connection and reply.
        const reply = await this._call(
            IFACE_NAME,
            'Pair',
            new GLib.Variant('(s)', [link]),
            new GLib.VariantType('(s)'),
            60000
        );
        return reply.deepUnpack()[0];
    }

    async unpair(deviceId) {
        await this._call(
            IFACE_NAME,
            'Unpair',
            new GLib.Variant('(s)', [deviceId]),
            null
        );
    }

    async getProperties() {
        const reply = await this._call(
            PROPS_IFACE,
            'GetAll',
            new GLib.Variant('(s)', [IFACE_NAME]),
            new GLib.VariantType('(a{sv})')
        );
        const dict = reply.get_child_value(0).recursiveUnpack();
        return {
            deviceName: dict.DeviceName ?? '',
            downloadFolder: dict.DownloadFolder ?? '',
        };
    }

    async setDeviceName(name) {
        await this._call(
            PROPS_IFACE,
            'Set',
            new GLib.Variant('(ssv)', [
                IFACE_NAME,
                'DeviceName',
                new GLib.Variant('s', name),
            ]),
            null
        );
    }
}
