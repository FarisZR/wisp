import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

const QUIET_ZONE = 4;

export const QrCodeWidget = GObject.registerClass(
class QrCodeWidget extends Gtk.DrawingArea {
    _init() {
        super._init({
            content_width: 224,
            content_height: 224,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
            accessible_role: Gtk.AccessibleRole.IMG,
        });
        this.update_property(
            [Gtk.AccessibleProperty.LABEL],
            ['Pairing QR code']
        );

        this._qrWidth = 0;
        this._modules = null;

        this.set_draw_func((_area, cr, width, height) => {
            this._draw(cr, width, height);
        });
    }

    setCode(qrWidth, modules) {
        this._qrWidth = qrWidth;
        this._modules = modules;
        this.queue_draw();
    }

    clear() {
        this._qrWidth = 0;
        this._modules = null;
        this.queue_draw();
    }

    _draw(cr, width, height) {
        // Always dark on pure white regardless of system theme.
        cr.setSourceRGB(1, 1, 1);
        cr.paint();

        if (!this._qrWidth || !this._modules)
            return;

        const total = this._qrWidth + QUIET_ZONE * 2;
        const cell = Math.floor(Math.min(width, height) / total);
        if (cell < 1)
            return;

        const qrPixels = cell * this._qrWidth;
        const ox = Math.floor((width - qrPixels) / 2);
        const oy = Math.floor((height - qrPixels) / 2);

        cr.setSourceRGB(0, 0, 0);
        for (let y = 0; y < this._qrWidth; y++) {
            const row = y * this._qrWidth;
            for (let x = 0; x < this._qrWidth; x++) {
                if (this._modules[row + x] === 1)
                    cr.rectangle(ox + x * cell, oy + y * cell, cell, cell);
            }
        }
        cr.fill();
    }
});
