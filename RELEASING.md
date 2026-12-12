# Releasing QuietClip

1. **Version:** bump `version` in `Cargo.toml` and add a `CHANGELOG.md` entry.
2. **Build and test:**
   ```
   cargo build --release
   cargo test --release
   ```
3. **Benchmark gate (M5):** close games, game launchers and heavy apps, keep the display awake, and
   make sure Windows.Graphics.Capture works (the CaptureService is enabled). Then, with an FFmpeg
   build that has `gfxcapture` and `hevc_nvenc`:
   ```
   powershell -ExecutionPolicy Bypass -File bench\bench.ps1 -Reference C:\path\to\ffmpeg.exe
   ```
   The baseline is FFmpeg capturing the same monitor; without `-Reference` it is "nothing running",
   which no 30 fps capture can match. Paste the verdict into the changelog entry, and report any
   disturbed runs as measured.
4. **Smoke test the release exe:** start it, wait 30 s, press Alt+F9, and check that the clip plays
   with sound in Windows Media Player, VLC, a browser and Discord. Check that the tray menu items
   work (pause/resume, clip length, mic, monitor).
5. **Package:**
   ```
   powershell -ExecutionPolicy Bypass -File tools\package.ps1
   ```
   This writes `dist\quietclip-<version>-x64.exe` and `dist\SHA256SUMS.txt`.
6. **Publish:** commit, tag `v<version>`, push, then
   ```
   gh release create v<version> dist\quietclip-<version>-x64.exe dist\SHA256SUMS.txt --title "QuietClip <version>" --notes-file dist\NOTES.md
   ```

Code signing (planned): sign `dist\quietclip-<version>-x64.exe` with `signtool sign /fd sha256 /tr
<timestamp-url> /td sha256 ...` before computing the checksums.

Not yet automated: a clean-machine test on a fresh Windows 11 VM with an NVIDIA GPU.
