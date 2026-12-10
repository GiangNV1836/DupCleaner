# M0 gate status

This report records the initial implementation state. M0 is **not yet passed**;
Windows runtime and hardware-dependent checks must be completed on Windows.

| Gate | Current evidence | Status |
| --- | --- | --- |
| G1 — no listening TCP port | The app has no HTTP server or network plugin; only Tauri's local IPC is configured. A Windows `netstat -ano` check is still required. | Pending manual check |
| G2 — portable data | Startup creates `data/webview` beside the executable and points WebView2 there. USB execution and registry monitoring have not been tested. | Partial |
| G3 — drag and drop | Tauri native drop events are forwarded to the folder list. Internal Pointer Events and Explorer testing are not complete. | Partial |
| G4 — mixed-DPI displays | No suitable Windows multi-monitor test environment was available. | Pending manual check |
| G5 — Vietnamese input | Vietnamese and English resources are present; Telex/VNI input needs manual Windows testing. | Pending manual check |
| G6 — size and memory | No release executable or memory benchmark has been produced. | Pending measurement |
| G7 — scan speed | The scanner uses parallel BLAKE3 hashing and exact byte verification. The million-file SSD benchmark has not been run. | Pending measurement |
| G8 — Windows CI artifact | `.github/workflows/ci.yml` defines Windows tests, release build, and executable artifact upload. CI has not yet run in this repository. | Configured, pending run |

The Linux core tests pass locally. The Tauri shell could not be checked in this
Linux environment because GTK development libraries are absent; the Windows
cross-check also requires the MSVC assembler (`ml64.exe`). The configured
Windows CI runner is the intended environment for validating the shell.
