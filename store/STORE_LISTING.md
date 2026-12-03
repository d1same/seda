# Microsoft Store Submission Guide for Seda

## 1. Create Free Partner Center Account ($0)
1. Sign up at https://partner.microsoft.com/dashboard (Individual or Company developer account — **$0** registration fee).
2. Complete identity verification.
3. Click **Apps and games → New product → MSIX or PWA app** and reserve your app name (e.g. **Seda**).
4. Open **Product management → Product identity** and copy the exact values for:
   - `Package/Identity/Name`
   - `Package/Identity/Publisher` (`CN=...`)
   - `Package/Properties/PublisherDisplayName`

## 2. Build the Store MSIX with Your Exact Identity
Run from `seda/`:
```powershell
.\scripts\build-msix.ps1 `
  -IdentityName "<Package/Identity/Name from Partner Center>" `
  -Publisher "<Package/Identity/Publisher from Partner Center>" `
  -PublisherDisplayName "<PublisherDisplayName from Partner Center>"
```
Upload the generated `Seda_<version>_x64.msix` directly to Partner Center (Microsoft signs it automatically with Microsoft's Store certificate).

## 3. Store Listing Copy (Ready to Paste)

- **Short description:**
  Private, offline voice typing and AI meeting notes for Windows in 99+ languages. Works locally on your PC — nothing ever leaves your device.

- **Description:**
  Seda turns your voice into clean text anywhere on Windows and writes structured notes for your meetings and calls — running 100% locally on your own hardware after a one-time AI model download.

  - **99+ languages & accent-smart recognition:** Speak naturally with automatic language detection across 99+ languages, or pick from 23 direct languages (including English, Spanish, French, German, Arabic, Chinese, Japanese, Korean, Hindi, Portuguese, Italian, Russian, Turkish, and a dedicated fine-tuned Persian + English model). Built-in audio normalization and GPU beam-search rescue handle quiet microphones, fast speech, and diverse accents.
  - **Self-learning as you go:** Fix a misspelled name, accent mishearing, or technical term in History or your meeting notes and Seda learns it safely — feeding your personal vocabulary, learned fixes, and meeting attendees directly back into speech recognition and writing cleanup.
  - **Push-to-talk voice typing & Fix My Text:** Hold or tap a global shortcut to dictate cleanly into email, chat, tickets, docs, or code editors with automatic punctuation, self-correction ("no wait, actually…") cleanup, and app-aware formatting. Select text anywhere to polish grammar, adjust tone, or translate locally.
  - **Private meeting & call notes for 30+ apps:** Automatically detects calls across Microsoft Teams, Zoom, Google Meet & browser calls, Webex, Slack, RingCentral, Amazon Chime, 8x8, Vonage, Dialpad, Aircall, Nextiva, 3CX, Cisco Jabber, Mitel, Avaya, Skype, SIP softphones, and more — capturing your mic and system audio locally with echo cancellation and zero meeting bots.
  - **Ask Seda & Split Calls:** Ask questions across one meeting or all your past meetings with clickable source citations, turn any call into a copy-paste ticket update or follow-up email (with clean CSS-free copy), or split back-to-back / on-hold calls into separate notes.
  - **100% offline & private after setup:** No account, no cloud uploads, no telemetry. On first launch, Seda downloads open-weight Whisper and Gemma AI model files locally to your PC (SHA-256 verified); after setup, everything runs completely offline.

- **Product features (Microsoft Store bullets):**
  1. Offline voice typing in 99+ languages with auto-detect & 23 direct language presets
  2. Accent-friendly speech recognition with audio normalization and GPU beam rescue
  3. Self-learning personal dictionary & safe accent/name fixes that improve as you use it
  4. Automatic call detection across 30+ apps (Teams, Zoom, Meet, Webex, Slack, RingCentral, 3CX & more)
  5. Local AI meeting notes, action items, custom templates, and multi-call splitting — no bots
  6. Ask Seda across one or all past meetings with clickable citations and clean CSS-free copy
  7. Fix My Text overlay to polish grammar, adjust tone, or translate selected text locally
  8. 100% local processing after one-time open-weight model download — no account or cloud uploads

- **Search terms (up to 7):**
  voice typing, speech to text, meeting notes, offline transcription, dictation, multilingual, AI notes

- **Privacy Policy URL:**
  `https://github.com/d1same/seda/blob/main/PRIVACY.md`

- **Notes for Certification (copy into Submission → Notes for certification):**
  > Seda is a local desktop dictation and meeting-notes utility.
  > - `runFullTrust` is required for: (1) registering a global push-to-talk hotkey (`WH_KEYBOARD_LL` / `WH_MOUSE_LL`), (2) pasting dictated text into the user's active window (`SendInput` / UI Automation), (3) capturing system audio loopback (WASAPI) during user-initiated meeting recordings, (4) reading local Windows microphone ConsentStore keys, running process names, and browser window titles for optional call-start detection, (5) optionally querying classic Microsoft Outlook's local COM interface (only when already open) for the current meeting's subject and attendee names, and (6) running the bundled local AI inference server (`llama\llama-server.exe`) bound strictly to `127.0.0.1` with a per-launch random API key.
  > - Startup is declared via `windows.startupTask` (`Enabled="false"` by default) so users opt in through Windows Startup Apps.
  > - First-run Setup downloads open-weight AI model data files (`.bin` and `.gguf` weights only, SHA-256 verified) from Hugging Face / GitHub Releases. No executable code is downloaded at runtime.
  > - All audio, transcripts, and notes stay strictly local on the user's PC.
