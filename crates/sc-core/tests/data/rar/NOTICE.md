# RAR test fixtures

These archives are copied unmodified from the test suite of the `rars` crate, version
0.13.3 (https://github.com/bitplane/rars, `tests/fixtures/`). They are released under the
Apache License, Version 2.0 (`LICENSE-Apache-2.0.txt` in this folder). Per the suite's
`LICENSES.md`, they were made for that project from synthetic payloads, archived by a RAR
encoder (or by rars); none of the files below is listed there as third-party content.

| File | From | Made with (per the suite's READMEs) | Password |
|---|---|---|---|
| `stored.rar`, `solid.rar` | `rar50/` | RAR 5 | |
| `multivol.part1..3.rar` | `rar50/` | RAR 5, volumes | |
| `solid_multivol.part01..06.rar` | `rar50/` | RAR 5, solid volumes | |
| `encrypted_members_multivol.part1..4.rar` | `rar50/` | RAR 7.23 `rar a -ma5 -m0 -v2k -tsm -ppassword` | `password` |
| `header_encrypted.rar` | `rar50/` | RAR 5 `-hp` | `password` |
| `header_encrypted_stored_multivol.part1..3.rar` | `rar50/` | WinRAR 7.12 `rar a -ma5 -v2k -m0 -hppassword` | `password` |
| `flat_links.rar` | `rar50/` | RAR 7 on macOS, every RAR 5 link kind | |
| `zeroed_password_check.rar` | `rar50/` | RAR 5, password check value zeroed | `secret` |
| `compressed_text_rar300.rar` | `rar15_40/rar300/` | RAR 3.00 | |
| `multivol_oldnaming_rar300.rar`, `.r00` | `rar15_40/rar300/` | RAR 3.00, old volume naming | |
| `multivol_newnaming_rar300.part01..02.rar` | `rar15_40/rar300/` | RAR 3.00, new volume naming | |
| `rar4_password.rar` | `rar15_40/encrypted/` | RAR 3.93 `-m3 -ppassword` | `password` |
| `rar4_header_encrypted.rar` | `rar15_40/encrypted/` | RAR 3.93 `-m3 -hppassword` | `password` |
| `rar4_mixed_visible_names_password.rar` | `rar15_40/encrypted/` | WinRAR 4.20 under Wine | `known-pass` |
