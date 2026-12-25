import Adw from 'gi://Adw?version=1';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';

import {WispWindow} from './window.js';

const APP_ID = 'io.github.fariszr.Wisp';

const APP_CSS = `
.wisp-qr-frame {
    background-color: #ffffff;
    border-radius: 12px;
    padding: 12px;
    border: 1px solid rgba(0, 0, 0, 0.12);
}

.wisp-drop-hover {
    outline: 2px solid var(--accent-bg-color, #3584e4);
    outline-offset: -2px;
    border-radius: 12px;
}

.wisp-transfer-progress trough,
.wisp-transfer-progress progress {
    min-height: 4px;
}
`;

function loadCssAndIcons() {
    const display = Gdk.Display.get_default();
    if (!display)
        return;

    const provider = new Gtk.CssProvider();
    provider.load_from_string(APP_CSS);
    Gtk.StyleContext.add_provider_for_display(
        display,
        provider,
        Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
    );

    // When run directly from the source tree, make our icons discoverable.
    const selfDir = Gio.File.new_for_uri(import.meta.url).get_parent();
    const repoIcons = selfDir?.get_parent()?.get_child('data')?.get_child('icons');
    if (repoIcons?.query_exists(null)) {
        Gtk.IconTheme.get_for_display(display).add_search_path(repoIcons.get_path());
    }
}

// The daemon owns io.github.fariszr.Wisp on the session bus, so the UI app
// runs NON_UNIQUE to keep the same application_id for desktop/Wayland matching
// without colliding with the daemon's bus name.
const app = new Adw.Application({
    application_id: APP_ID,
    flags: Gio.ApplicationFlags.NON_UNIQUE | Gio.ApplicationFlags.HANDLES_COMMAND_LINE,
});

app.add_main_option(
    'pair',
    0,
    GLib.OptionFlags.NONE,
    GLib.OptionArg.NONE,
    'Open on the pairing page',
    null
);

app.connect('startup', () => {
    loadCssAndIcons();
    app.set_accels_for_action('win.pair', ['<Control>n']);
    app.set_accels_for_action('win.preferences', ['<Control>comma']);
    app.set_accels_for_action('win.close', ['<Control>w', '<Control>q']);
});

app.connect('command-line', (_app, cmdline) => {
    const options = cmdline.get_options_dict();
    const openPair = options.contains('pair');

    const argv = cmdline.get_arguments().slice(1);
    const pairLink = argv.find(arg => arg.startsWith('wisp://')) ?? null;

    let win = app.active_window;
    if (!win)
        win = new WispWindow(app);
    win.present();

    if (openPair)
        win.openPairPage();
    if (pairLink)
        win.promptPairLink(pairLink);

    return 0;
});

app.connect('activate', () => {
    let win = app.active_window;
    if (!win)
        win = new WispWindow(app);
    win.present();
});

const status = app.run([System.programInvocationName, ...ARGV]);
System.exit(status);
