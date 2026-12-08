**Windows 10 or 11, 64-bit. No installer, no admin rights.** Download
`trantor.exe`, put it anywhere, and run it. To remove it, delete the exe and
the folder `%LOCALAPPDATA%\Trantor`.

SHA-256 of `trantor.exe`:

```
__SHA256__
```

### What's new in this release

__CHANGES__

### Check the download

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
disk. Search by file name and by the words inside documents works offline
from the first run.

**Search by meaning needs a model that is not included in the download.**
On first run Trantor offers to fetch it (BGE small English, about 134 MB)
and does so only if you say yes; a model already on disk is used without
asking. With it, a search for *pump pressure problems* also finds a report
that only says *the reservoir pump lost pressure*.

**For fast search by meaning, also download `onnxruntime.dll` and put it
next to `trantor.exe`** (the ZIP already has it there). It is Microsoft's
ONNX Runtime, which indexes many times faster, above all on older
processors; Trantor turns its telemetry off. Without it Trantor still works,
just more slowly. It needs the Microsoft Visual C++ runtime, which most PCs
already have.

**The AI assistant is optional and off until you set it up.** Point it at
any OpenAI-compatible service (a local one or a hosted one); settings are
saved only after a successful connection test, and the key is kept in
Windows Credential Manager. It then summarises documents, PDFs, sheets and
pictures in the background and answers questions from your files with
numbered sources. Every place that sends content says that the service can
read it. Without it, Trantor makes no network calls apart from the model
download you agree to.

This is an early build: expect rough edges. The index moves to schema
version 6, so older builds will refuse an index this one has opened. The
source is licensed under Apache-2.0.
