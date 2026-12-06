**Windows 10 or 11, 64-bit. No installer, no admin rights.** Download
`trantor.exe`, put it anywhere, and run it. To remove it, delete the exe and
the folder `%LOCALAPPDATA%\Trantor`.

SHA-256 of `trantor.exe`:

```
__SHA256__
```

Check it before you run it:

```powershell
Get-FileHash .\trantor.exe
```

`trantor-windows-x64.zip` holds the same app plus `trantor-cli.exe`, the
command-line version; `checksums.txt` lists the SHA-256 of both downloads.

The file is not code-signed, so SmartScreen will say *Windows protected your
PC* the first time you run it. If the hash matches, choose **More info →
Run anyway**.

It was built by GitHub Actions from the commit this tag points at, not on
anyone's desktop, and carries a provenance attestation you can check:

```powershell
gh attestation verify .\trantor.exe -R __REPO__
```

Trantor reads only the folders you tick, and keeps its index on your own
disk. **Search by meaning is optional and the model is not included**: the
app downloads it (about 134 MB) only when you ask, and that is its only
network access. File names and document text are searchable without it.

This is an early build: expect rough edges, and no compatibility promise
for the index between versions. The source is licensed under Apache-2.0.
