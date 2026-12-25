import Adw from 'gi://Adw?version=1';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

import {cleanBusError, WispClient} from './bus.js';
import {QrCodeWidget} from './qr.js';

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

function isFinalPhase(phase) {
    return phase === 'done' || phase === 'failed' || phase === 'cancelled';
}

function devicesKey(devices) {
    return JSON.stringify(devices.map(d => [d.id, d.name, d.kind, d.connected]));
}

function isLink(text) {
    const trimmed = text.trim();
    return (trimmed.startsWith('https://') || trimmed.startsWith('http://'))
        && !/\s/.test(trimmed);
}

function formatSize(bytes) {
    if (bytes < 1000)
        return `${bytes} B`;
    let value = bytes;
    let unit = 'B';
    for (const next of ['kB', 'MB', 'GB', 'TB']) {
        value /= 1000;
        unit = next;
        if (value < 1000)
            break;
    }
    return `${value.toFixed(1)} ${unit}`;
}

function formatTransferSubtitle(t) {
    switch (t.phase) {
    case 'connecting':
        return `Connecting to ${t.deviceName}`;
    case 'waiting':
        return `Waiting for ${t.deviceName}`;
    case 'active': {
        const dir = t.incoming ? `From ${t.deviceName}` : `To ${t.deviceName}`;
        if (t.total > 0) {
            const pct = Math.min(100, Math.max(0, Math.round((t.done / t.total) * 100)));
            return `${dir} · ${pct}% of ${formatSize(t.total)}`;
        }
        return dir;
    }
    case 'done': {
        const dir = t.incoming ? `From ${t.deviceName}` : `Sent to ${t.deviceName}`;
        if (t.text) {
            const preview = t.text.replace(/\s+/g, ' ').trim();
            const short = preview.length > 60 ? `${preview.slice(0, 57)}…` : preview;
            return `${dir} · ${short}`;
        }
        return dir;
    }
    case 'failed':
        return t.error
            ? `${t.deviceName} · ${t.error}`
            : `Failed with ${t.deviceName}`;
    case 'cancelled':
        return `Cancelled · ${t.deviceName}`;
    default:
        return t.deviceName;
    }
}

function transferIconName(t) {
    if (t.phase === 'failed')
        return 'dialog-error-symbolic';
    if (t.phase === 'done')
        return 'object-select-symbolic';
    return t.incoming ? 'folder-download-symbolic' : 'document-send-symbolic';
}

export const WispWindow = GObject.registerClass(
class WispWindow extends Adw.ApplicationWindow {
    _init(application) {
        super._init({
            application,
            title: 'Wisp',
            default_width: 460,
            default_height: 580,
            width_request: 340,
            height_request: 360,
        });

        this._devices = [];
        this._devicesKey = null;
        this._transfers = new Map();
        this._transferOrder = [];
        this._deviceName = '';
        this._downloadFolder = '';
        this._pairingActive = false;
        this._pairingLink = '';
        this._daemonAvailable = false;
        this._pendingPairLink = null;

        this._deviceRows = [];
        this._transferRows = new Map();

        this._toastOverlay = new Adw.ToastOverlay();
        this._navView = new Adw.NavigationView();
        this._toastOverlay.set_child(this._navView);
        this.set_content(this._toastOverlay);

        this._buildActions();
        this._buildMainPage();
        this._buildPairPage();

        this._navView.add(this._mainPage);

        this._navView.connect('popped', (_view, page) => {
            if (page === this._pairPage)
                this._stopPairingSession();
        });

        this.connect('close-request', () => {
            if (this._pairingActive) {
                this._pairingActive = false;
                this._client?.stopPairing()
                    .catch(() => {})
                    .finally(() => {
                        this._client?.destroy();
                        this._client = null;
                        this.destroy();
                    });
                return true;
            }
            this._cleanup();
            return false;
        });

        this._client = new WispClient({
            onDaemonAppeared: () => this._loadAll(),
            onDaemonVanished: () => {
                this._daemonAvailable = false;
                this._devices = [];
                this._devicesKey = null;
                this._transfers.clear();
                this._transferOrder = [];
                this._syncMainStack();
            },
            onDevicesChanged: () => this._refreshDevices(),
            onTransferChanged: t => this._onTransferChanged(t),
            onPaired: name => this._onDevicePaired(name),
            onPropertiesChanged: props => {
                if (typeof props.deviceName === 'string')
                    this._deviceName = props.deviceName;
                if (typeof props.downloadFolder === 'string')
                    this._downloadFolder = props.downloadFolder;
            },
        });
        this._client.start();
        this._loadAll();
    }

    _cleanup() {
        if (this._pairingActive) {
            this._pairingActive = false;
            this._client?.stopPairing().catch(() => {});
        }
        this._client?.destroy();
        this._client = null;
    }

    _buildActions() {
        const pairAction = new Gio.SimpleAction({name: 'pair'});
        pairAction.connect('activate', () => this.openPairPage());
        this.add_action(pairAction);

        const prefsAction = new Gio.SimpleAction({name: 'preferences'});
        prefsAction.connect('activate', () => this._openPreferences());
        this.add_action(prefsAction);

        const aboutAction = new Gio.SimpleAction({name: 'about'});
        aboutAction.connect('activate', () => this._openAbout());
        this.add_action(aboutAction);

        const closeAction = new Gio.SimpleAction({name: 'close'});
        closeAction.connect('activate', () => this.close());
        this.add_action(closeAction);
    }

    _buildMainPage() {
        const toolbar = new Adw.ToolbarView();
        const header = new Adw.HeaderBar();

        const addButton = new Gtk.Button({
            icon_name: 'list-add-symbolic',
            tooltip_text: 'Add device',
            action_name: 'win.pair',
        });
        addButton.update_property([Gtk.AccessibleProperty.LABEL], ['Add device']);
        header.pack_start(addButton);

        const menu = new Gio.Menu();
        menu.append('Preferences', 'win.preferences');
        menu.append('About Wisp', 'win.about');

        const menuButton = new Gtk.MenuButton({
            icon_name: 'open-menu-symbolic',
            tooltip_text: 'Main menu',
            menu_model: menu,
            primary: true,
        });
        menuButton.update_property([Gtk.AccessibleProperty.LABEL], ['Main menu']);
        header.pack_end(menuButton);

        toolbar.add_top_bar(header);

        this._mainStack = new Gtk.Stack({
            transition_type: Gtk.StackTransitionType.CROSSFADE,
        });

        // Empty state
        const emptyStatus = new Adw.StatusPage({
            icon_name: 'io.github.fariszr.Wisp-symbolic',
            title: 'No devices yet',
            description: 'Pair a phone or computer to send files between them.',
        });
        const emptyAddBtn = new Gtk.Button({
            label: 'Add device',
            halign: Gtk.Align.CENTER,
            action_name: 'win.pair',
        });
        emptyAddBtn.add_css_class('suggested-action');
        emptyAddBtn.add_css_class('pill');
        emptyStatus.set_child(emptyAddBtn);
        this._mainStack.add_named(emptyStatus, 'empty');

        // Unavailable daemon state
        this._offlineStatus = new Adw.StatusPage({
            icon_name: 'network-offline-symbolic',
            title: 'Service unavailable',
            description: 'Could not reach the Wisp background service.',
        });
        const retryBtn = new Gtk.Button({
            label: 'Try again',
            halign: Gtk.Align.CENTER,
        });
        retryBtn.add_css_class('pill');
        retryBtn.connect('clicked', () => this._loadAll());
        this._offlineStatus.set_child(retryBtn);
        this._mainStack.add_named(this._offlineStatus, 'offline');

        // Content list (devices + recent transfers)
        const scrolled = new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            vexpand: true,
        });
        const clamp = new Adw.Clamp({
            maximum_size: 560,
            tightening_threshold: 360,
            margin_top: 18,
            margin_bottom: 24,
            margin_start: 12,
            margin_end: 12,
        });
        const contentBox = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 24,
        });

        this._devicesGroup = new Adw.PreferencesGroup({
            title: 'Devices',
            description: 'Select a device or drop files on it to send.',
        });
        contentBox.append(this._devicesGroup);

        this._transfersGroup = new Adw.PreferencesGroup({
            title: 'Recent transfers',
            visible: false,
        });
        this._clearBtn = new Gtk.Button({
            label: 'Clear',
            valign: Gtk.Align.CENTER,
            visible: false,
        });
        this._clearBtn.add_css_class('flat');
        this._clearBtn.connect('clicked', () => this._clearFinished());
        this._transfersGroup.set_header_suffix(this._clearBtn);
        contentBox.append(this._transfersGroup);

        clamp.set_child(contentBox);
        scrolled.set_child(clamp);
        this._mainStack.add_named(scrolled, 'content');

        toolbar.set_content(this._mainStack);

        this._mainPage = new Adw.NavigationPage({
            tag: 'main',
            title: 'Wisp',
            child: toolbar,
        });
    }

    _buildPairPage() {
        const toolbar = new Adw.ToolbarView();
        toolbar.add_top_bar(new Adw.HeaderBar());

        const scrolled = new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            vexpand: true,
        });
        const clamp = new Adw.Clamp({
            maximum_size: 460,
            tightening_threshold: 340,
            margin_top: 18,
            margin_bottom: 24,
            margin_start: 12,
            margin_end: 12,
        });
        const box = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 20,
        });

        // QR card
        const qrSection = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 12,
            halign: Gtk.Align.CENTER,
        });

        this._qrFrame = new Gtk.Box({
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
        });
        this._qrFrame.add_css_class('wisp-qr-frame');

        this._qrStack = new Gtk.Stack({
            transition_type: Gtk.StackTransitionType.CROSSFADE,
        });

        const spinnerBox = new Gtk.Box({
            width_request: 224,
            height_request: 224,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
        });
        spinnerBox.append(new Adw.Spinner({
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
            hexpand: true,
            vexpand: true,
        }));
        this._qrStack.add_named(spinnerBox, 'loading');

        this._qrWidget = new QrCodeWidget();
        this._qrStack.add_named(this._qrWidget, 'qr');

        this._qrErrorLabel = new Gtk.Label({
            label: 'Could not generate pairing code.',
            wrap: true,
            width_request: 224,
            height_request: 224,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
        });
        this._qrStack.add_named(this._qrErrorLabel, 'error');

        this._qrFrame.append(this._qrStack);
        qrSection.append(this._qrFrame);

        const qrHint = new Gtk.Label({
            label: 'Scan this code with Wisp on the other device.',
            wrap: true,
            justify: Gtk.Justification.CENTER,
        });
        qrHint.add_css_class('dim-label');
        qrSection.append(qrHint);

        this._copyLinkBtn = new Gtk.Button({
            label: 'Copy pairing link',
            halign: Gtk.Align.CENTER,
            sensitive: false,
        });
        this._copyLinkBtn.add_css_class('flat');
        this._copyLinkBtn.connect('clicked', () => {
            if (!this._pairingLink)
                return;
            this.get_clipboard().set(this._pairingLink);
            this._toast('Pairing link copied');
        });
        qrSection.append(this._copyLinkBtn);
        box.append(qrSection);

        // Paste a link group
        const linkGroup = new Adw.PreferencesGroup({
            title: 'Or paste a link',
        });

        this._linkEntry = new Adw.EntryRow({
            title: 'Pairing link',
            show_apply_button: false,
        });
        this._linkEntry.connect('entry-activated', () => this._submitPairLink());

        this._pairSubmitBtn = new Gtk.Button({
            label: 'Pair',
            valign: Gtk.Align.CENTER,
            sensitive: false,
        });
        this._pairSubmitBtn.add_css_class('suggested-action');
        this._pairSubmitBtn.connect('clicked', () => this._submitPairLink());
        this._linkEntry.add_suffix(this._pairSubmitBtn);

        this._linkEntry.connect('notify::text', () => {
            const hasText = this._linkEntry.get_text().trim().length > 0;
            this._pairSubmitBtn.sensitive = hasText && !this._pairingInFlight;
        });

        linkGroup.add(this._linkEntry);
        box.append(linkGroup);

        clamp.set_child(box);
        scrolled.set_child(clamp);
        toolbar.set_content(scrolled);

        this._pairPage = new Adw.NavigationPage({
            tag: 'pair',
            title: 'Add device',
            child: toolbar,
        });
    }

    openPairPage() {
        if (this._navView.visible_page !== this._pairPage)
            this._navView.push(this._pairPage);
        this._startPairingSession();
    }

    promptPairLink(link) {
        const trimmed = link.trim();
        if (!trimmed)
            return;
        if (!this._daemonAvailable) {
            this._pendingPairLink = trimmed;
            return;
        }
        this._pendingPairLink = null;

        const dialog = new Adw.AlertDialog({
            heading: 'Pair with this device?',
            body: 'Paired devices can send files to this computer without asking.',
        });
        dialog.add_response('cancel', 'Cancel');
        dialog.add_response('pair', 'Pair');
        dialog.set_response_appearance('pair', Adw.ResponseAppearance.SUGGESTED);
        dialog.set_default_response('pair');
        dialog.set_close_response('cancel');

        dialog.connect('response', (_dlg, response) => {
            if (response === 'pair')
                this._pairWithLink(trimmed);
        });
        dialog.present(this);
    }

    async _loadAll() {
        try {
            const [devices, transfers, props] = await Promise.all([
                this._client.listDevices(),
                this._client.listTransfers(),
                this._client.getProperties(),
            ]);
            this._daemonAvailable = true;
            this._devices = devices;
            this._deviceName = props.deviceName;
            this._downloadFolder = props.downloadFolder;

            this._transfers.clear();
            this._transferOrder = [];
            for (const t of transfers) {
                this._transfers.set(t.id, t);
                this._transferOrder.push(t.id);
            }
            this._renderMainState();

            if (this._pendingPairLink)
                this.promptPairLink(this._pendingPairLink);
        } catch (err) {
            this._daemonAvailable = false;
            this._offlineStatus.description = cleanBusError(err);
            this._renderMainState();
        }
    }

    async _refreshDevices() {
        try {
            this._devices = await this._client.listDevices();
            this._daemonAvailable = true;
            if (this._syncMainStack())
                this._rebuildDevicesGroup();
        } catch (err) {
            this._toast(cleanBusError(err));
        }
    }

    async _refreshTransfers() {
        try {
            const transfers = await this._client.listTransfers();
            this._transfers.clear();
            this._transferOrder = [];
            for (const t of transfers) {
                this._transfers.set(t.id, t);
                this._transferOrder.push(t.id);
            }
            if (this._syncMainStack())
                this._rebuildTransfersGroup();
        } catch (err) {
            this._toast(cleanBusError(err));
        }
    }

    _onTransferChanged(transfer) {
        if (!transfer.id)
            return;
        this._daemonAvailable = true;
        const known = this._transfers.has(transfer.id);
        this._transfers.set(transfer.id, transfer);
        if (!known) {
            this._transferOrder.unshift(transfer.id);
            if (this._syncMainStack())
                this._rebuildTransfersGroup();
            return;
        }
        const rowHandle = this._transferRows.get(transfer.id);
        if (rowHandle && rowHandle.phase === transfer.phase && isRunningPhase(transfer.phase)) {
            rowHandle.update(transfer);
        } else if (this._syncMainStack()) {
            this._rebuildTransfersGroup();
        }
    }

    _onDevicePaired(name) {
        this._refreshDevices();
        if (this._navView.visible_page === this._pairPage) {
            this._pairingActive = false;
            this._navView.pop();
        }
        this._toast(`Paired with ${name}`);
    }

    _syncMainStack() {
        if (!this._daemonAvailable) {
            this._mainStack.set_visible_child_name('offline');
            return false;
        }

        if (this._devices.length === 0 && this._transferOrder.length === 0) {
            this._mainStack.set_visible_child_name('empty');
            return false;
        }

        this._mainStack.set_visible_child_name('content');
        return true;
    }

    _renderMainState() {
        if (!this._syncMainStack())
            return;
        this._rebuildDevicesGroup();
        this._rebuildTransfersGroup();
    }

    _rebuildDevicesGroup() {
        const key = devicesKey(this._devices);
        if (key === this._devicesKey)
            return;
        this._devicesKey = key;

        for (const row of this._deviceRows)
            this._devicesGroup.remove(row);
        this._deviceRows = [];

        this._devicesGroup.visible = this._devices.length > 0;

        for (const device of this._devices) {
            const row = new Adw.ActionRow({
                title: device.name,
                subtitle: device.connected ? 'Connected' : '',
                activatable: true,
                use_markup: false,
            });

            row.add_prefix(new Gtk.Image({
                icon_name: deviceIconName(device.kind),
                valign: Gtk.Align.CENTER,
            }));

            const actions = new Gtk.Box({
                spacing: 4,
                valign: Gtk.Align.CENTER,
            });

            const clipBtn = new Gtk.Button({
                icon_name: 'edit-paste-symbolic',
                tooltip_text: 'Send clipboard text',
                valign: Gtk.Align.CENTER,
            });
            clipBtn.add_css_class('flat');
            clipBtn.update_property(
                [Gtk.AccessibleProperty.LABEL],
                [`Send clipboard text to ${device.name}`]
            );
            clipBtn.connect('clicked', () => this._sendClipboard(device));
            actions.append(clipBtn);

            const removeBtn = new Gtk.Button({
                icon_name: 'user-trash-symbolic',
                tooltip_text: 'Remove device',
                valign: Gtk.Align.CENTER,
            });
            removeBtn.add_css_class('flat');
            removeBtn.update_property(
                [Gtk.AccessibleProperty.LABEL],
                [`Remove ${device.name}`]
            );
            removeBtn.connect('clicked', () => this._confirmRemoveDevice(device));
            actions.append(removeBtn);

            row.add_suffix(actions);
            row.connect('activated', () => this._chooseAndSend(device));

            // Accept files dragged onto the device row.
            const dropTarget = Gtk.DropTarget.new(Gdk.FileList.$gtype, Gdk.DragAction.COPY);
            dropTarget.connect('enter', () => {
                row.add_css_class('wisp-drop-hover');
                return Gdk.DragAction.COPY;
            });
            dropTarget.connect('leave', () => {
                row.remove_css_class('wisp-drop-hover');
            });
            dropTarget.connect('drop', (_target, value) => {
                row.remove_css_class('wisp-drop-hover');
                const files = value?.get_files?.() ?? [];
                const uris = [];
                for (const file of files) {
                    if (file.get_path() !== null)
                        uris.push(file.get_uri());
                }
                if (uris.length === 0) {
                    this._toast('Only local files can be sent');
                    return false;
                }
                this._sendFiles(device, uris);
                return true;
            });
            row.add_controller(dropTarget);

            this._devicesGroup.add(row);
            this._deviceRows.push(row);
        }
    }

    _rebuildTransfersGroup() {
        for (const handle of this._transferRows.values())
            this._transfersGroup.remove(handle.row);
        this._transferRows.clear();

        const transfers = this._transferOrder
            .map(id => this._transfers.get(id))
            .filter(Boolean);

        // Running transfers first, then most recent finished.
        transfers.sort((a, b) => Number(isRunningPhase(b.phase)) - Number(isRunningPhase(a.phase)));

        this._transfersGroup.visible = transfers.length > 0;
        this._clearBtn.visible = transfers.some(t => isFinalPhase(t.phase));

        for (const t of transfers) {
            const handle = this._createTransferRow(t);
            this._transfersGroup.add(handle.row);
            this._transferRows.set(t.id, handle);
        }
    }

    _createTransferRow(t) {
        const row = new Adw.ActionRow({
            title: t.title || 'Transfer',
            subtitle: formatTransferSubtitle(t),
            use_markup: false,
            activatable: false,
        });

        const icon = new Gtk.Image({
            icon_name: transferIconName(t),
            valign: Gtk.Align.CENTER,
        });
        if (t.phase === 'failed')
            icon.add_css_class('error');
        else if (t.phase === 'done')
            icon.add_css_class('success');
        row.add_prefix(icon);

        let progressBar = null;
        if (isRunningPhase(t.phase)) {
            const suffixBox = new Gtk.Box({
                spacing: 8,
                valign: Gtk.Align.CENTER,
            });

            if (t.phase === 'active' && t.total > 0) {
                progressBar = new Gtk.ProgressBar({
                    fraction: Math.min(1, Math.max(0, t.done / t.total)),
                    width_request: 72,
                    valign: Gtk.Align.CENTER,
                });
                progressBar.add_css_class('wisp-transfer-progress');
                suffixBox.append(progressBar);
            }

            const cancelBtn = new Gtk.Button({
                icon_name: 'process-stop-symbolic',
                tooltip_text: 'Cancel',
                valign: Gtk.Align.CENTER,
            });
            cancelBtn.add_css_class('flat');
            cancelBtn.update_property(
                [Gtk.AccessibleProperty.LABEL],
                [`Cancel ${t.title || 'transfer'}`]
            );
            cancelBtn.connect('clicked', () => this._cancelTransfer(t.id));
            suffixBox.append(cancelBtn);
            row.add_suffix(suffixBox);
        } else if (t.phase === 'done') {
            const suffixBox = new Gtk.Box({
                spacing: 4,
                valign: Gtk.Align.CENTER,
            });

            if (t.text) {
                if (isLink(t.text)) {
                    const openBtn = new Gtk.Button({
                        label: 'Open',
                        valign: Gtk.Align.CENTER,
                    });
                    openBtn.add_css_class('flat');
                    openBtn.connect('clicked', () => this._openUri(t.text.trim()));
                    suffixBox.append(openBtn);
                }
                const copyBtn = new Gtk.Button({
                    icon_name: 'edit-copy-symbolic',
                    tooltip_text: 'Copy text',
                    valign: Gtk.Align.CENTER,
                });
                copyBtn.add_css_class('flat');
                copyBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Copy text']);
                copyBtn.connect('clicked', () => {
                    this.get_clipboard().set(t.text);
                    this._toast('Copied');
                });
                suffixBox.append(copyBtn);
            } else if (t.incoming && t.saved.length > 0) {
                const openBtn = new Gtk.Button({
                    icon_name: 'folder-open-symbolic',
                    tooltip_text: 'Open',
                    valign: Gtk.Align.CENTER,
                });
                openBtn.add_css_class('flat');
                openBtn.update_property(
                    [Gtk.AccessibleProperty.LABEL],
                    [`Open ${t.title || 'received files'}`]
                );
                openBtn.connect('clicked', () => this._openSaved(t.saved));
                suffixBox.append(openBtn);
            }

            if (suffixBox.get_first_child())
                row.add_suffix(suffixBox);
        }

        return {
            row,
            phase: t.phase,
            update(next) {
                row.subtitle = formatTransferSubtitle(next);
                if (progressBar && next.total > 0)
                    progressBar.fraction = Math.min(1, Math.max(0, next.done / next.total));
            },
        };
    }

    _chooseAndSend(device) {
        const dialog = new Gtk.FileDialog({
            title: `Send to ${device.name}`,
            accept_label: 'Send',
        });
        dialog.open_multiple(this, null, (dlg, res) => {
            let list;
            try {
                list = dlg.open_multiple_finish(res);
            } catch (err) {
                if (!err.matches(Gtk.DialogError, Gtk.DialogError.DISMISSED))
                    this._toast(err.message);
                return;
            }
            const uris = [];
            for (let i = 0; i < list.get_n_items(); i++) {
                const file = list.get_item(i);
                if (file && file.get_path() !== null)
                    uris.push(file.get_uri());
            }
            if (uris.length > 0)
                this._sendFiles(device, uris);
            else
                this._toast('Only local files can be sent');
        });
    }

    async _sendFiles(device, uris) {
        try {
            await this._client.send(device.id, uris);
            this._toast(`Sending to ${device.name}`);
            await this._refreshTransfers();
        } catch (err) {
            this._toast(cleanBusError(err));
        }
    }

    _sendClipboard(device) {
        this.get_clipboard().read_text_async(null, (clipboard, res) => {
            let text;
            try {
                text = clipboard.read_text_finish(res);
            } catch {
                text = null;
            }
            if (!text || !text.length) {
                this._toast('Clipboard has no text');
                return;
            }
            this._client.sendText(device.id, text)
                .then(() => {
                    this._toast(`Sending text to ${device.name}`);
                    return this._refreshTransfers();
                })
                .catch(err => this._toast(cleanBusError(err)));
        });
    }

    async _cancelTransfer(transferId) {
        try {
            await this._client.cancel(transferId);
        } catch (err) {
            this._toast(cleanBusError(err));
        }
    }

    async _clearFinished() {
        try {
            await this._client.clearFinished();
            await this._refreshTransfers();
        } catch (err) {
            this._toast(cleanBusError(err));
        }
    }

    _openSaved(paths) {
        if (!paths.length)
            return;
        const target = paths.length === 1
            ? Gio.File.new_for_path(paths[0])
            : Gio.File.new_for_path(GLib.path_get_dirname(paths[0]));
        const launcher = new Gtk.FileLauncher({file: target});
        launcher.launch(this, null, (l, res) => {
            try {
                l.launch_finish(res);
            } catch (err) {
                this._toast(err.message);
            }
        });
    }

    _openUri(uri) {
        const launcher = new Gtk.UriLauncher({uri});
        launcher.launch(this, null, (l, res) => {
            try {
                l.launch_finish(res);
            } catch (err) {
                this._toast(err.message);
            }
        });
    }

    _confirmRemoveDevice(device) {
        const dialog = new Adw.AlertDialog({
            heading: `Remove ${device.name}?`,
            body: 'You will need to pair again to send files between these devices.',
        });
        dialog.add_response('cancel', 'Cancel');
        dialog.add_response('remove', 'Remove');
        dialog.set_response_appearance('remove', Adw.ResponseAppearance.DESTRUCTIVE);
        dialog.set_default_response('cancel');
        dialog.set_close_response('cancel');

        dialog.connect('response', (_dlg, response) => {
            if (response === 'remove')
                this._removeDevice(device);
        });
        dialog.present(this);
    }

    async _removeDevice(device) {
        try {
            await this._client.unpair(device.id);
            this._toast(`Removed ${device.name}`);
            await this._refreshDevices();
        } catch (err) {
            this._toast(cleanBusError(err));
        }
    }

    async _startPairingSession() {
        this._pairingActive = true;
        this._pairingLink = '';
        this._copyLinkBtn.sensitive = false;
        this._linkEntry.set_text('');
        this._qrWidget.clear();
        this._qrStack.set_visible_child_name('loading');

        try {
            const {link, width, modules} = await this._client.startPairing();
            if (!this._pairingActive) {
                this._client?.stopPairing().catch(() => {});
                return;
            }
            this._pairingLink = link;
            this._qrWidget.setCode(width, modules);
            this._qrStack.set_visible_child_name('qr');
            this._copyLinkBtn.sensitive = true;
        } catch (err) {
            if (!this._pairingActive)
                return;
            this._qrErrorLabel.label = cleanBusError(err);
            this._qrStack.set_visible_child_name('error');
        }
    }

    _stopPairingSession() {
        if (!this._pairingActive)
            return;
        this._pairingActive = false;
        this._pairingLink = '';
        this._qrWidget.clear();
        this._client?.stopPairing().catch(() => {});
    }

    _submitPairLink() {
        const link = this._linkEntry.get_text().trim();
        if (!link || this._pairingInFlight)
            return;
        this._pairWithLink(link);
    }

    async _pairWithLink(link) {
        this._pairingInFlight = true;
        this._linkEntry.sensitive = false;
        this._pairSubmitBtn.sensitive = false;

        try {
            const name = await this._client.pair(link);
            this._linkEntry.set_text('');
            if (this._navView.visible_page === this._pairPage)
                this._navView.pop();
            this._toast(`Paired with ${name}`);
            await this._refreshDevices();
        } catch (err) {
            this._toast(cleanBusError(err));
        } finally {
            this._pairingInFlight = false;
            this._linkEntry.sensitive = true;
            this._pairSubmitBtn.sensitive = this._linkEntry.get_text().trim().length > 0;
        }
    }

    _openPreferences() {
        const dialog = new Adw.PreferencesDialog({
            title: 'Preferences',
        });
        const page = new Adw.PreferencesPage();
        const group = new Adw.PreferencesGroup({
            title: 'This computer',
        });

        const nameRow = new Adw.EntryRow({
            title: 'Device name',
            text: this._deviceName,
            show_apply_button: true,
        });
        nameRow.connect('apply', () => {
            const next = nameRow.get_text().trim();
            this._client.setDeviceName(next)
                .then(async () => {
                    const props = await this._client.getProperties();
                    this._deviceName = props.deviceName;
                    nameRow.set_text(this._deviceName);
                    this._toast('Device name updated');
                })
                .catch(err => this._toast(cleanBusError(err)));
        });
        group.add(nameRow);

        const folderRow = new Adw.ActionRow({
            title: 'Download folder',
            subtitle: this._downloadFolder || 'Downloads',
            use_markup: false,
        });
        const openFolderBtn = new Gtk.Button({
            icon_name: 'folder-open-symbolic',
            tooltip_text: 'Open download folder',
            valign: Gtk.Align.CENTER,
        });
        openFolderBtn.add_css_class('flat');
        openFolderBtn.update_property(
            [Gtk.AccessibleProperty.LABEL],
            ['Open download folder']
        );
        openFolderBtn.connect('clicked', () => {
            if (this._downloadFolder)
                this._openSaved([this._downloadFolder]);
        });
        folderRow.add_suffix(openFolderBtn);
        group.add(folderRow);

        page.add(group);
        dialog.add(page);
        dialog.present(this);
    }

    _openAbout() {
        const about = new Adw.AboutDialog({
            application_name: 'Wisp',
            application_icon: 'io.github.fariszr.Wisp',
            version: '0.1.0',
            developer_name: 'FarisZR',
            website: 'https://github.com/FarisZR/wisp',
            issue_url: 'https://github.com/FarisZR/wisp/issues',
            license_type: Gtk.License.MIT_X11,
        });
        about.present(this);
    }

    _toast(title) {
        this._toastOverlay.add_toast(new Adw.Toast({
            title,
            timeout: 3,
        }));
    }
});
