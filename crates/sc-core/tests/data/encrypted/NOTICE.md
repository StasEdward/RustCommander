# Encrypted zip and 7z fixtures

Made for this project on 2026-12-21 by a small program with the `zip` 9 and `sevenz-rust2`
0.25 crates, from the short texts they hold. The password of every entry is `secret`.

| File | What is encrypted |
|---|---|
| `encrypted.zip` | `aes.txt` (AES-256), `zipcrypto.txt` (ZipCrypto); `plain.txt` is not |
| `encrypted_data.7z` | the data of `first.txt` and `second.txt` (AES-256, one solid block) |
| `encrypted_names.7z` | the same, and the names |
