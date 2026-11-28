#!/usr/bin/env python3
"""Tune the Fast foil material on an Ubuntu OpenCL device."""

import argparse
import math
from pathlib import Path
import sys

from opencl_backend import OpenCLRenderer


DEFAULT_SIZE = (960, 600)
MAX_PIXELS = 4096 * 4096
DEFAULT_VALUES = (20.0, 8.0, 0.88, 3)
CONTROLS = (
    ("Yaw", -48.0, 48.0, 1.0, 0),
    ("Pitch", -40.0, 40.0, 1.0, 0),
    ("Strength", 0.0, 2.0, 0.01, 2),
    ("Orders", 1, 3, 1, 0),
)


def material_source():
    folder = Path(__file__).resolve().parent
    return "\n".join((folder / name).read_text(encoding="utf-8")
                     for name in ("diffraction_material.glsl", "swatch.glsl"))


def render(renderer, size, values):
    yaw, pitch, strength, orders = values
    return renderer.render(*size, math.radians(yaw), math.radians(pitch), strength, int(orders))


def capture(renderer, args, values):
    from PIL import Image

    pixels, milliseconds = render(renderer, args.size, values)
    Image.frombytes("RGBA", args.size, pixels).save(args.capture, format="PNG")
    print(f"{renderer.device_name} · {milliseconds:.3f} ms kernel · {args.capture}")


def show_window(renderer, size, starting_values):
    try:
        import gi
        gi.require_version("Gtk", "4.0")
        gi.require_version("Gdk", "4.0")
        from gi.repository import Gdk, Gio, GLib, Gtk
    except (ImportError, ValueError) as error:
        raise RuntimeError("The interactive preview requires python3-gi and gir1.2-gtk-4.0") from error

    app = Gtk.Application(flags=Gio.ApplicationFlags.NON_UNIQUE)
    failed = False

    def activate(_app):
        nonlocal failed
        window = Gtk.ApplicationWindow(application=app, title="Fast Diffraction")
        window.set_default_size(1000, 766)

        layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
        layout.set_margin_top(12)
        layout.set_margin_bottom(12)
        layout.set_margin_start(16)
        layout.set_margin_end(16)
        window.set_child(layout)

        picture = Gtk.Picture(can_shrink=True, content_fit=Gtk.ContentFit.CONTAIN,
                              vexpand=True, focusable=True)
        picture.set_alternative_text("Rendered curved foil swatch")
        layout.append(picture)

        controls = Gtk.Grid(column_spacing=12, row_spacing=3)
        layout.append(controls)
        sliders = []
        redraw_pending = False

        def redraw():
            nonlocal redraw_pending, failed
            redraw_pending = False
            values = [slider.get_value() for slider in sliders]
            try:
                pixels, milliseconds = render(renderer, size, values)
            except RuntimeError as error:
                print(f"Fast Diffraction: {error}", file=sys.stderr)
                failed = True
                app.quit()
                return GLib.SOURCE_REMOVE
            texture = Gdk.MemoryTexture.new(*size, Gdk.MemoryFormat.R8G8B8A8,
                                            GLib.Bytes.new(pixels), size[0] * 4)
            picture.set_paintable(texture)
            status.set_label(f"OpenCL · {renderer.device_name} · {size[0]} × {size[1]}"
                             f" · {milliseconds:.3f} ms kernel")
            return GLib.SOURCE_REMOVE

        def queue_redraw(_slider):
            nonlocal redraw_pending
            if not redraw_pending:
                redraw_pending = True
                GLib.idle_add(redraw)

        for index, ((name, low, high, step, digits), value) in enumerate(zip(CONTROLS, starting_values)):
            column, row = divmod(index, 2)
            label = Gtk.Label(label=name, xalign=0)
            slider = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, low, high, step)
            slider.set_hexpand(True)
            slider.set_digits(digits)
            slider.set_draw_value(True)
            slider.set_value_pos(Gtk.PositionType.RIGHT)
            slider.set_value(value)
            slider.update_property([Gtk.AccessibleProperty.LABEL], [name])
            slider.connect("value-changed", queue_redraw)
            controls.attach(label, column * 2, row, 1, 1)
            controls.attach(slider, column * 2 + 1, row, 1, 1)
            sliders.append(slider)

        footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
        layout.append(footer)
        status = Gtk.Label(xalign=0, hexpand=True)
        status.add_css_class("dim-label")
        footer.append(status)
        keys = Gtk.Label(label="← ↑ ↓ → Tilt   ·   1–3 Orders")
        keys.add_css_class("dim-label")
        footer.append(keys)

        def reset(_button=None):
            for slider, value in zip(sliders, DEFAULT_VALUES):
                slider.set_value(value)

        reset_button = Gtk.Button(label="Reset")
        reset_button.set_tooltip_text("Reset (R)")
        reset_button.connect("clicked", reset)
        footer.append(reset_button)

        def key_pressed(_controller, keyval, _keycode, _state):
            key = Gdk.keyval_name(keyval)
            if key in ("Left", "Right", "Down", "Up") and isinstance(window.get_focus(), Gtk.Scale):
                return False
            if key in ("1", "2", "3"):
                sliders[3].set_value(int(key))
            elif key in ("Left", "Right"):
                sliders[0].set_value(sliders[0].get_value() + (-2 if key == "Left" else 2))
            elif key in ("Down", "Up"):
                sliders[1].set_value(sliders[1].get_value() + (-2 if key == "Down" else 2))
            elif key in ("r", "R"):
                reset()
            elif key == "Escape":
                window.close()
            else:
                return False
            return True

        keyboard = Gtk.EventControllerKey()
        keyboard.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        keyboard.connect("key-pressed", key_pressed)
        window.add_controller(keyboard)
        window.set_focus(picture)
        queue_redraw(None)
        window.present()

    app.connect("activate", activate)
    result = app.run([])
    return 1 if failed else result


def bounded_float(low, high):
    def parse(value):
        number = float(value)
        if not low <= number <= high:
            raise argparse.ArgumentTypeError(f"expected a number from {low:g} to {high:g}")
        return number

    return parse


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--size", type=int, nargs=2, metavar=("WIDTH", "HEIGHT"), default=DEFAULT_SIZE)
    parser.add_argument("--capture", type=Path, metavar="PNG", help="Save one frame and exit")
    parser.add_argument("--yaw", type=bounded_float(-48, 48), default=DEFAULT_VALUES[0], metavar="DEGREES")
    parser.add_argument("--pitch", type=bounded_float(-40, 40), default=DEFAULT_VALUES[1], metavar="DEGREES")
    parser.add_argument("--strength", type=bounded_float(0, 2), default=DEFAULT_VALUES[2])
    parser.add_argument("--orders", type=int, choices=range(1, 4), default=DEFAULT_VALUES[3])
    args = parser.parse_args()
    if min(args.size) <= 0:
        parser.error("render width and height must be positive")
    if math.prod(args.size) > MAX_PIXELS:
        parser.error(f"render size must fit within {MAX_PIXELS:,} pixels")
    values = (args.yaw, args.pitch, args.strength, args.orders)
    try:
        renderer = OpenCLRenderer(material_source())
        try:
            if args.capture is not None:
                capture(renderer, args, values)
                return 0
            return show_window(renderer, args.size, values)
        finally:
            renderer.close()
    except (RuntimeError, OSError, ImportError, ValueError) as error:
        print(f"Fast Diffraction: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
