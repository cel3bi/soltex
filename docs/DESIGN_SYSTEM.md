# Design system

Everything on screen comes from `crates/ui`. Pages in `crates/app` place its controls and add words; they never pick a colour, a font size or a corner radius themselves.

## The look

Flat and quiet, like a good instrument. A dark rail, a slightly lighter canvas, thin lines between rows and one accent colour for the thing you can act on. No cards, shadows, gradients or glass.

| | Dark | Light |
| --- | --- | --- |
| Rail and title bar | `#181818` | `#F0F0F0` |
| Canvas | `#1F1F1F` | `#FAFAFA` |
| Accent (Coral, the default) | `#F76F53` | darkened until it is readable on the canvas |

- **Accent.** Eight presets or any colour. `theme::Accent` works out the shade for dark and light, and `readable_on` picks black or white text for it. A test checks the contrast of every preset and of extreme custom colours.
- **Type.** Segoe UI for text, its Light weight for page titles and big readings, Consolas for data that lines up. All three come with Windows.
- **Icons.** Segoe Fluent Icons, or Segoe MDL2 Assets on Windows 10. Names are in `icon.rs`.
- **Shape.** Corners of 4 px, controls 32 px high, rows separated by a line of one pixel.
- **Motion.** 100 ms fades on hover and switches. None when Windows or Soltex is set to reduce animations.

## Building a page

```rust
page(ui, "Tools", false, |_| {}, |ui| {
    section(ui, "Windows", "");
    if Row::new("Always on top").hint("Win+Ctrl+T keeps the window in front.").switch(ui, &mut on) {
        app.set(&ALWAYS_ON_TOP, on);
    }
});
```

- `Row` is one setting: words on the left, control on the right. It stacks them when the page is narrow, and search can scroll to it and highlight it.
- `expander` is a row that opens, `notice` a message with room for a button, `confirm` a question before something that affects a lot.
- `eq_editor` and `fan_editor` are the curves. Both work with the keyboard: arrows move a point, Shift moves it further.

## Words

- Say what it does, in the words people use: "File name extensions", not "HideFileExt".
- One short hint where the title isn't enough. No hint when it is.
- Buttons are verbs. Errors say what happened and what to do next.
- Sentence case everywhere.

## Every control

- has a name for screen readers and works from the keyboard, with a visible focus ring;
- keeps its place when its state changes, so nothing jumps under the mouse;
- works at 100% to 200% text size and in a window 420 pixels wide.

`cargo test -p soltex-ui -p soltex-app` draws every control and page in dark and light, small and large. Set `SOLTEX_SHOTS` to a folder to look at the pictures.
