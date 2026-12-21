# Passwords for zip and 7z — design

## Intent

Encrypted RAR archives open with a password since 2026-12-08; an encrypted zip or 7z gives
"Encrypted archives are not supported yet". The user asked to finish the archive items of the
roadmap, in order, passwords first (2026-12-21). The dialog and the password plumbing of RAR
are ready for this; what is missing is the reading.

## Goals

- **zip**: entries encrypted with ZipCrypto or AES (128/192/256). Names are never encrypted in
  a zip, so the archive opens and lists as today. Enter, F3, F4 and F5 on an encrypted entry
  ask for the password first, exactly as for a RAR whose files only are encrypted.
- **7z**: data encrypted with AES-256, with or without encrypted names.
  - Names encrypted: Enter on the archive asks for the password before it lists, as for a RAR
    with encrypted names. Cancel stays in the folder.
  - Names not encrypted: it lists; Enter, F3, F4, F5 on an entry ask first.
- A wrong password asks again for Enter, F3 and F4; in an F5 job it is the per-file error
  "Wrong password" (or "Wrong password or the archive is damaged" where the format cannot
  tell) with Retry, which asks for the password, and Skip. Same as RAR.
- The password is kept in memory while a tab shows the archive, never saved; the same code
  as RAR keeps and forgets it.
- One password per archive. A zip whose entries have different passwords asks again at the
  first entry the kept one does not open.
- "Encrypted archives are not supported yet" no longer appears for zip and 7z.

## Non-goals

- Creating encrypted archives or encrypting entries (packing is the next step). Writing into
  an encrypted zip stays as it is: untouched entries are copied encrypted, new ones are not,
  and overwriting an encrypted entry is asked about.
- Remembering passwords between runs, a list of passwords to try.
- Older zip encryptions (PKWARE strong encryption): they keep a "not supported" error.

## Anti-goals

- A password in the settings file, a log, or any file.
- A zip or 7z that is not encrypted working any other way than today, or slower.

## Constraints

- Found in a throwaway test with the crates (2026-12-21):
  - `zip` 9: `by_index` on an encrypted entry fails with "Password required";
    `by_index_decrypt(i, password)` reads AES and ZipCrypto. A wrong AES password gives
    `InvalidPassword`; a wrong ZipCrypto one is caught by its check byte only 255 times in
    256, otherwise the data fails as damaged.
  - `sevenz-rust2` 0.25 with `aes256`: a missing password is `PasswordRequired`, a wrong one
    `MaybeBadPassword` (it cannot tell a wrong password from damage), for the names and for
    the data alike.
- New crate features: `zip/aes-crypto` and `sevenz-rust2/aes256`. RAR already brings `aes`
  and `sha2`.
- Extraction, the index cache and the app are already written for a password that RAR
  needs; zip and 7z are behind `format != Format::Rar` checks.

## Approaches

1. **Use the RAR path for zip and 7z** (picked): the readers and the extractor take the
   archive's password as RAR's do, and map the crates' errors to the existing password
   codes. The app needs no new question, dialog or state.
2. A password dialog of its own for zip and 7z: dropped, it would be a second copy of what
   exists.

## Decided

- What is above follows the user's "as for RAR" (2026-12-21).
- My calls: a wrong ZipCrypto password that passes the check byte and a wrong 7z password are
  "Wrong password or the archive is damaged"; a wrong AES zip password is "Wrong password".

## Left to the builder

- Where the format checks are lifted, and the mapping of each crate error to a code.
- Tests, with archives made in the tests by the crates themselves (AES and ZipCrypto zip
  entries, 7z with and without encrypted names): listing, extraction with no, a wrong and the
  right password, a solid 7z, a zip with two passwords. A smoke test that opens such
  archives in the app and answers the password dialog. README.
