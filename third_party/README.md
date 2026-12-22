# Third-party sources

Both are compiled into the program (`crates/sc-scintilla/build.rs`); their licenses are in
`scintilla/License.txt` and `lexilla/License.txt` (the same permissive license of both).

| Library   | Version | Archive                                      | SHA-256 |
|-----------|---------|----------------------------------------------|---------|
| Scintilla | 5.7.0   | https://www.scintilla.org/scintilla570.zip   | `3c295e5d84694b35e5cb7094b78fad617fcc0287390935e381ec2b66d09bb32e` |
| Lexilla   | 5.6.0   | https://www.scintilla.org/lexilla560.zip     | `141f6b226e537205ae42ebbc847d912884aff7b6dc3a0b2b63a1225348ac2fb9` |

## What is here, and what was changed

Only the folders that the build needs are copied (`include`, `src`, `win32` of Scintilla;
`include`, `lexlib`, `lexers` of Lexilla). Each file was compared byte for byte with the
archive above: **all are identical to the originals, except one**:

- `lexilla/Lexilla.cxx` (`src/Lexilla.cxx` in the archive) lists only the lexers that this
  program uses (the lexers that are not copied are removed from the list, and a comment says so).
  Nothing else in it differs.

`version.txt` of each folder is the one of the archive, written by hand (`570`, `560`).

To update: unpack the new archives, copy the same folders over, and cut the list of lexers in
`Lexilla.cxx` to the ones in `lexers/` again.
