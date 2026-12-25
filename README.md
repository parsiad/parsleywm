<h1>
  <img src="res/logo.svg" width="40" alt="">
  parsleywm
</h1>

A slot-based tiling window manager.

In many tiling window managers, you arrange windows.
In parsleywm, you arrange slots and assign windows to them.
When you close a window or move it to another workspace, its slot stays in place.

[Watch the demo (1:47, 1080p)](https://github.com/user-attachments/assets/3ee2866c-8079-4572-a399-2809fd48682f)

## Usage

Clone and build the release target:

```bash
git clone https://github.com/parsiad/parsleywm.git
cd parsleywm
cargo install --path .
```

To use parsleywm with `startx`, add the following to the end of your `~/.xinitrc`:

```bash
exec ~/.cargo/bin/parsleywm
```

## Related window managers

[herbstluftwm](https://herbstluftwm.org/tutorial.html) also separates the layout from the windows it contains.
Its frames can hold several windows, and you typically edit the focused frame with the keyboard.
In parsleywm,
each slot holds at most one window, and you edit the layout with the mouse.
