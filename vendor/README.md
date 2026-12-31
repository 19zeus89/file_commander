# Changed libraries

The parts of [hayro](https://github.com/LaurenzV/hayro) 0.10.0 by Laurenz Stampfl (Apache-2.0 OR MIT,
see the licences in the directories) that draw PDF documents. They are changed here, because documents
with large pictures on every page took seconds per page:

- `hayro-syntax`: AES decryption by the instructions of the processor (crate `aes`); JPEG pictures are
  decoded at 1/2, 1/4 or 1/8 of their size, if they are drawn that small (`ImageDecodeParams::reduction`).
- `hayro-syntax` also takes pictures from outside of the document (`outside.rs`): the pages made of office
  files refer to the pictures in these files, so they are read only when they are seen.
- `hayro-interpret`: large pictures are made smaller before their colours are converted
  (`x_object/decode/reduce.rs`); colours that repeat are converted once (`x_object/decode/colors.rs`);
  a soft mask tells its area and can be drawn apart from the page (`SoftMask::area`, `interpret_moved`).
- `hayro`: decoded pictures are shared by pages, sizes and threads, and several threads can decode the
  pictures of a page (`pictures.rs`); a soft mask is drawn only where it is and not on the whole page.

Examples, changelogs and the tests that need other crates or files are left out. To go back to the published
crates remove `[patch.crates-io]` in the main `Cargo.toml`; `commander-pdf` uses `Pictures`,
`decode_pictures` and `RenderCache::with_pictures` of this version.

## tr

Not a copy but a replacement: only the trait `Translator`, which Slint 1.18 wants for translations that come
from outside of the program. The published crate brings gettext along, and nothing here reads such files: the
languages are `lang/*.json`, see `crates/core/src/i18n.rs` and `translate_with` in `crates/ui/src/lib.rs`.
