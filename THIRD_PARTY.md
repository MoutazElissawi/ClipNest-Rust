# Licensing and third-party software

ClipNest is licensed under the GNU GPL, version 3 or any later version (see LICENSE.txt). It loads libobs, which is GPL-2.0-or-later, and its windows are built with Slint, used here under the GPL version 3.

- OBS Studio/libobs 32.2.2, bundled unmodified in the installer: https://github.com/obsproject/obs-studio/releases/tag/32.2.2 (GPL-2.0-or-later; includes dependencies with their own notices).
- Slint: https://github.com/slint-ui/slint (GPL-3.0-only option).
- Other Rust packages: Cargo.lock lists them. The installer adds `notices\THIRD-PARTY-LICENSES.txt` with every package's source and licence text.
- Rust standard library: https://github.com/rust-lang/rust (MIT or Apache-2.0).
- Sora font: https://github.com/google/fonts/tree/main/ofl/sora (SIL Open Font License 1.1, in assets/Sora-OFL.txt).
- Microsoft Visual C++ runtime files, bundled unmodified in the installer under Microsoft's redistribution terms.

- FFmpeg 9.1, bundled unmodified in the installer as separate programs that ClipNest starts (GPL-3.0). Its licence and source details are in `tools\ffmpeg`: https://ffmpeg.org/legal.html
- whisper.cpp 1.9.6, build b5907 (MIT), bundled unmodified in the installer as a separate program for auto captions: https://github.com/ggml-org/whisper.cpp. Its speech model, OpenAI's Whisper small (MIT), is downloaded from Hugging Face the first time captions are used.

ClipNest is not affiliated with OBS, Slint, NVIDIA, AMD, Valve or Epic.
