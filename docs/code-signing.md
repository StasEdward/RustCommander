# Code signing with SignPath

Release builds are signed through [SignPath.io](https://about.signpath.io) under the free
open-source program of the [SignPath Foundation](https://signpath.org). The certificate is
issued to the SignPath Foundation, so Windows shows **SignPath Foundation** as the publisher
of `RustCommander.exe`.

Why: an unsigned exe has no reputation, and Microsoft Defender's machine-learning
detections (for example `Trojan:Win32/Bearfoos.B!ml` on v0.1.22) and SmartScreen treat it
most strictly. A signature from a certificate with a reputation makes false positives much
rarer, but cannot rule them out.

## How it works

The [release workflow](../.github/workflows/release.yml) builds the exe as before, then, when
the repository variable `SIGNPATH_ORGANIZATION_ID` is set:

1. uploads the unsigned exe as an artifact of the run (`RustCommander-unsigned-<attempt>`);
2. submits a signing request to SignPath with that artifact and the product version
   (`X.Y.Z.0`);
3. waits until an approver approves the request in SignPath (up to 5 hours), downloads the
   signed exe and checks its signature and file version;
4. packages, attests and releases the **signed** exe, with the SignPath note and a link to the
   code signing policy in the release notes.

SignPath checks on its side that the artifact comes from a GitHub-hosted run of this
repository, and that the exe's version resource says "Rust Commander" and the version passed
(see [`.signpath/artifact-configuration.xml`](../.signpath/artifact-configuration.xml)).

Without the variable nothing changes: releases are built and published unsigned, and their
notes say so. Pull request builds are never signed.

If a request is not approved in time, or is denied, the release job fails and no tag or
release is made. Re-run the job once the request can be approved: the version is computed
again from the tags, so it stays the same.

## Setting it up (the maintainer's part)

1. **Multi-factor authentication** on GitHub and, later, on SignPath, for everyone in the
   project. The SignPath Foundation requires it.
2. **Apply** at <https://signpath.org/apply> for a free open-source subscription. The README
   already has the [Code signing policy](../README.md#code-signing-policy) section the
   Foundation asks for. Approval can take from a few days to a few weeks.
3. Once approved, in SignPath:
   - add the predefined trusted build system **GitHub.com** to the organization and link it
     to the project;
   - create the project (for example slug `RustCommander`) and set its **artifact
     configuration** to the contents of
     [`.signpath/artifact-configuration.xml`](../.signpath/artifact-configuration.xml);
   - create a **release-signing** signing policy with the Foundation's certificate, and
     yourself as approver;
   - create a CI user with **Submitter** permission on that policy, and an API token for it.
4. In GitHub, *Settings > Secrets and variables > Actions*:
   - secret `SIGNPATH_API_TOKEN`: the CI user's API token;
   - variables `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG` and
     `SIGNPATH_SIGNING_POLICY_SLUG`.

   The next merge to `main` then makes a signed release. Approve its request in SignPath (or
   from the e-mail SignPath sends), and the job finishes on its own.

## Checking a signed release

In the exe's *Properties > Digital Signatures*, or:

```powershell
Get-AuthenticodeSignature .\RustCommander.exe | Format-List Status, SignerCertificate
```

`Status` must be `Valid` and the signer the SignPath Foundation.
