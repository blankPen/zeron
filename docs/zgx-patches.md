# Two fixes that belong to zgx, not to Zeron

Zeron's interface is zgx (https://github.com/zeronsh/zgx), pinned by revision
in `apps/zgx/Cargo.toml` (every `zgx*` and `winit` dependency sits on the same
rev). Two of the problems a Chinese input method brings live in zgx (and in the
winit it vendors), not in Zeron: the patches here are what zgx needs, to be
applied in the zgx repository, and the rev bumped here afterwards.

Both patches were made against the pinned rev
`b9e744dddf5f05affba571f0c69aa579c34e1e3a` and compile against it
(`cargo build -p zgx --offline --lib`, `cargo build -p winit --offline`).

## `zgx-ime-punctuation.patch` — a punctuation the input method transformed

Touches `vendor/winit/src/platform_impl/macos/view.rs` (zgx vendors winit).

**What it looks like.** In the main composer, typing a Chinese comma 「，」 or a
Chinese enumeration comma 「、」 with the input method on puts an ASCII `,` or
`/` in the draft. The IME did the right thing: the key it saw was `,` or `/`,
and it committed the punctuation that means the same in Chinese. The app threw
that commit away and took the raw key instead.

**Why.** winit's macOS `insertText:` only commits when the view has marked
text:

```rust
// Commit only if we have marked text.
if unsafe { self.hasMarkedText() } && self.is_ime_enabled() && !is_control {
```

A punctuation commit comes with no marked text at all — the IME composed
nothing, it only transformed the key — so the commit was dropped here and the
key event (`event.rs` / `keyboard_input.rs`) reached the application as the
ASCII `,` or `/`.

**The fix.** winit keeps the characters of the key being handled
(`key_characters`, set where the key event is turned into its characters). If
the input method commits something *other* than the key's own characters, the
commit is the input method's answer to the key, and it is committed: the
commit is accepted with or without marked text.

## `zgx-atom-preedit-spans.patch` — the atoms of a text with a composition in it

Touches `crates/zgx/src/widgets.rs`.

**What it looks like.** The execution log shows

```
something went wrong: end byte index 146 is not char boundary...
```

while a Chinese text is typed in the main window and a slash command is
started (`/`): the slash command's atoms (its name, its arguments) are laid
out over the draft, and the layout reads the draft at a byte offset that is
not on a character boundary.

**Why.** zgx keeps the atoms' ranges over the *committed* text, but the text
that shows is the committed text with the IME's composition (`preedit`) in it.
The composition sits at the cursor, so every atom after it is at a byte offset
that belongs to the committed text but not to the shown one: the layout slices
the shown text at that offset, and a Chinese character (three bytes) cut in
two is the panic.

**The fix.** The atom spans are made over the text that shows
(`composed_text`: the committed text with the composition in it, and where the
composition sits), and every atom's range is moved by the composition's length
when it sits after it (`shown_range`). The line cache's atom spans are then
keyed by the shown text's revision as well, so they are made again when the
composition moves.

## Landing them

1. A copy of zgx at the pinned rev:

   ```sh
   git clone https://github.com/zeronsh/zgx
   git -C zgx checkout b9e744dddf5f05affba571f0c69aa579c34e1e3a
   ```

2. The patches (from this repository's root):

   ```sh
   git -C zgx apply /path/to/zeron/docs/zgx-ime-punctuation.patch
   git -C zgx apply /path/to/zeron/docs/zgx-atom-preedit-spans.patch
   ```

3. Build and test zgx, then push a branch and open a pull request. The two
   changes are independent: either may land on its own.

4. When the rev is bumped here, every `zgx*` and `winit` dependency in
   `apps/zgx/Cargo.toml` moves to it together (they share one rev), and
   `Cargo.lock` is updated with it.

Until the rev is bumped, the two problems are still there on macOS: the
punctuation comes out as ASCII, and a Chinese text with a composition in it
can still panic the layout. The Zeron-side fixes for the other two problems
(an error when a custom worktree is enabled, and a Chinese character shown as
two replacement characters) do not wait for this.
