# smithay-clipboard, vendored for OpenRex

This is [smithay-clipboard](https://github.com/smithay/smithay-clipboard)
0.7.2 (MIT, see `LICENSE`), with one change:

**Startup race.** The clipboard's worker thread makes its own `wl_keyboard`
and data devices, and the clipboard works only after that keyboard gets an
`enter` event. Compositors send `enter` only to keyboards that exist when
the window gains focus, so if the window was focused before the worker got
that far, the clipboard reported "client doesn't have focus" until the
window lost and regained focus. Whether that happened depended on timing.

Now `Clipboard::new` waits (up to a second) until the worker has made its
keyboard and data devices and the compositor has seen them (two round
trips). Create the clipboard before the window and they always exist before
the window can be focused.

Also: a key event, which only the focused client gets, counts as proof of
focus, and `enter` marks the seat as the latest one, so a paste right after
focus works before any key is pressed.
