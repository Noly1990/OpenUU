// SPDX-License-Identifier: MIT
// OpenUU GNOME Wayland Single-Window Companion Bridge (GNOME Shell 45-50 ESM)

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import { Extension } from 'resource:///org/gnome/shell/extensions/extension.js';

const IFACE_XML = `
<node>
  <interface name="org.openuu.GnomeBridge">
    <method name="Ping">
      <arg type="s" direction="out" name="reply"/>
    </method>
    <method name="ListWindows">
      <arg type="s" direction="out" name="windows_json"/>
    </method>
    <method name="GetMonitorGeometry">
      <arg type="s" direction="out" name="geom_json"/>
    </method>
    <method name="FocusWindow">
      <arg type="u" direction="in" name="window_id"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
    <method name="ResizeWindow">
      <arg type="u" direction="in" name="window_id"/>
      <arg type="i" direction="in" name="width"/>
      <arg type="i" direction="in" name="height"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
    <method name="MoveResizeWindow">
      <arg type="u" direction="in" name="window_id"/>
      <arg type="i" direction="in" name="x"/>
      <arg type="i" direction="in" name="y"/>
      <arg type="i" direction="in" name="width"/>
      <arg type="i" direction="in" name="height"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
    <method name="CloseWindow">
      <arg type="u" direction="in" name="window_id"/>
      <arg type="b" direction="out" name="ok"/>
    </method>
  </interface>
</node>`;

export default class OpenUUBridgeExtension extends Extension {
    enable() {
        this._dbusImpl = Gio.DBusExportedObject.wrapJSObject(IFACE_XML, this);
        this._dbusImpl.export(Gio.DBus.session, '/org/openuu/GnomeBridge');
        this._ownerId = Gio.bus_own_name_on_connection(
            Gio.DBus.session,
            'org.openuu.GnomeBridge',
            Gio.BusNameOwnerFlags.REPLACE,
            null,
            null
        );
    }

    disable() {
        if (this._ownerId) {
            Gio.bus_unown_name(this._ownerId);
            this._ownerId = 0;
        }
        if (this._dbusImpl) {
            this._dbusImpl.unexport();
            this._dbusImpl = null;
        }
    }

    _findWindow(windowId) {
        for (const actor of global.get_window_actors()) {
            const win = actor.get_meta_window();
            if (win && (win.get_id() >>> 0) === (windowId >>> 0)) {
                return win;
            }
        }
        return null;
    }

    Ping() {
        return 'ok';
    }

    GetMonitorGeometry() {
        const idx = global.display.get_primary_monitor();
        const geom = global.display.get_monitor_geometry(idx);
        const scale = global.display.get_monitor_scale(idx);
        const [sw, sh] = global.display.get_size();
        return JSON.stringify({
            x: geom.x,
            y: geom.y,
            width: geom.width,
            height: geom.height,
            stage_width: sw,
            stage_height: sh,
            scale,
        });
    }

    ListWindows() {
        const actors = global.get_window_actors();
        const out = [];
        let z = 0;

        for (const actor of actors) {
            const win = actor.get_meta_window();
            if (!win || win.is_skip_taskbar() && win.get_window_type() === Meta.WindowType.DESKTOP) {
                continue;
            }
            const wtype = win.get_window_type();
            if (wtype === Meta.WindowType.DESKTOP || wtype === Meta.WindowType.DOCK) {
                continue;
            }

            const frame = win.get_frame_rect();
            const buf = win.get_buffer_rect();
            if (frame.width < 16 || frame.height < 16) {
                continue;
            }

            const parent = win.get_transient_for();
            let kind = 0;
            if (
                wtype === Meta.WindowType.MENU ||
                wtype === Meta.WindowType.DROPDOWN_MENU ||
                wtype === Meta.WindowType.POPUP_MENU ||
                wtype === Meta.WindowType.COMBO ||
                wtype === Meta.WindowType.TOOLTIP
            ) {
                kind = 2;
            } else if (
                parent !== null ||
                wtype === Meta.WindowType.DIALOG ||
                wtype === Meta.WindowType.MODAL_DIALOG ||
                wtype === Meta.WindowType.UTILITY
            ) {
                kind = 1;
            }

            const rawId = win.get_id();
            const leftExt = Math.max(0, frame.x - buf.x);
            const topExt = Math.max(0, frame.y - buf.y);
            const rightExt = Math.max(0, (buf.x + buf.width) - (frame.x + frame.width));
            const bottomExt = Math.max(0, (buf.y + buf.height) - (frame.y + frame.height));

            out.push({
                window_id: rawId >>> 0,
                mutter_id: rawId,
                parent_window_id: parent ? (parent.get_id() >>> 0) : 0,
                kind,
                pid: win.get_pid() >>> 0,
                wm_class: win.get_wm_class() || '',
                gtk_app_id: win.get_gtk_application_id() || win.get_sandboxed_app_id() || '',
                title: win.get_title() || '',
                x: frame.x,
                y: frame.y,
                width: frame.width,
                height: frame.height,
                ext_left: leftExt,
                ext_right: rightExt,
                ext_top: topExt,
                ext_bottom: bottomExt,
                is_minimized: Boolean(win.minimized),
                is_fullscreen: Boolean(win.is_fullscreen()),
                is_maximized: win.get_maximized ? win.get_maximized() !== 0 : false,
                z_order: z++,
            });
        }
        return JSON.stringify(out);
    }

    FocusWindow(windowId) {
        const win = this._findWindow(windowId);
        if (!win) return false;
        if (win.minimized) {
            win.unminimize();
        }
        win.activate(global.get_current_time());
        return true;
    }

    ResizeWindow(windowId, width, height) {
        const win = this._findWindow(windowId);
        if (!win || width < 64 || height < 48) return false;
        if (win.minimized) {
            win.unminimize();
        }
        if (win.get_maximized && win.get_maximized() !== 0) {
            win.unmaximize(Meta.MaximizeFlags.BOTH);
        }
        const rect = win.get_frame_rect();
        win.move_resize_frame(true, rect.x, rect.y, width, height);
        return true;
    }

    MoveResizeWindow(windowId, x, y, width, height) {
        const win = this._findWindow(windowId);
        if (!win || width < 64 || height < 48) return false;
        if (win.minimized) {
            win.unminimize();
        }
        if (win.get_maximized && win.get_maximized() !== 0) {
            win.unmaximize(Meta.MaximizeFlags.BOTH);
        }
        win.move_resize_frame(true, x, y, width, height);
        return true;
    }

    CloseWindow(windowId) {
        const win = this._findWindow(windowId);
        if (!win) return false;
        win.delete(global.get_current_time());
        return true;
    }
}
