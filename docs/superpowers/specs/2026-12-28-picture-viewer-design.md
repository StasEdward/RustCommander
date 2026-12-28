# Pictures in the viewer

Date: 2026-12-28. Status: built as written; the user chose WIC over a decoder in Rust.

## Intent

F3 on a picture shows the picture, at no cost in size: the exe stays small and gets no new crate.

## What the user sees

- F3 opens a picture in the same viewer window, fitted into it and never enlarged.
- **F** or a double click switches to the actual size and back. There the mouse drags the
  picture; the wheel (with Shift: sideways), the arrows, PgUp/PgDn and Home/End move it too.
- **H** shows the bytes and back, as for text.
- The status line: file size, format, width x height, scale, and `1 of N pictures` for an
  animation or a file of several pages.
- A file that cannot be decoded opens as text or hex, as before, and the status line says why.

## Rules

1. **Which files.** By extension only (`EXTENSIONS`), so F3 on any other file never runs a decoder.
   WIC then goes by the contents.
2. **Threads.** Read and decoded on the viewer's worker, with its "Loading..." window. Fitting is
   done on the UI thread, on all cores; while the window is being resized the last fitted picture
   is stretched, and fitted anew 100 ms after the sizes stop coming.
3. **Limits.** At most 64 M pixels (256 MB) are kept: a larger picture is made smaller while it is
   decoded, and "actual size" shows that. More than 1 G pixels or 1 GB of file is refused, and so
   is a file of which only the first 64 MB were read (removable or network disk).
4. **Upright.** The EXIF orientation of JPEG and TIFF is applied.
5. **Transparency** shows a light checkerboard, in the dark theme too: dark logos stay readable.
6. **Icons** show their largest picture; other files their first.

## Approaches

- **WIC (chosen).** Part of Windows, reached through the `windows` crate already there. It is C++
  code in our process: a decoder that crashes on a broken file ends the program and the copies
  running in it. Rule 1 narrows that; a decoder process of its own would remove it.
- The `image` crate: memory-safe, some 20 more crates, no HEIC or RAW.

## Left out

Animation, turning by hand, the next picture in the folder, copying the picture, color profiles.
