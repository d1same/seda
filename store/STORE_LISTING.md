# Microsoft Store Submission Guide for Seda

## 1. Create Free Partner Center Account (\$0)
1. Sign up at https://partner.microsoft.com/dashboard (Individual or Company developer account — **\$0** registration fee).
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
  Private, 100% offline voice typing and AI meeting notes for Windows. Speak in English, Persian, or both — nothing ever leaves your PC.

- **Description:**
  Seda turns your voice into clean text anywhere on Windows and writes structured notes for your meetings and calls — running 100% locally on your own hardware.

  - **Push-to-talk voice typing:** Hold a global shortcut to dictate cleanly into email, chat, tickets, docs, or code editors with automatic punctuation and self-correction cleanup.
  - **Private meeting & call notes:** Captures your microphone and system audio locally (no meeting bots joining your calls) to generate clear, scannable notes, decisions, and action items.
  - **Ask Seda:** Ask questions across one meeting or all your past meetings, or turn notes into a quick ticket update or follow-up email with clean, CSS-free copy & paste.
  - **Bilingual English & Persian (Farsi):** Seamlessly handles mixed English and Persian speech with automatic RTL formatting and custom vocabulary.
  - **100% offline & private:** No account, no cloud uploads, no telemetry. On first launch, Seda downloads open-weight Whisper and Gemma AI model files locally to your PC; after setup, everything runs completely offline.

- **Privacy Policy URL:**
  `https://github.com/d1same/seda/blob/main/PRIVACY.md`

- **Notes for Certification (copy into Submission → Notes for certification):**
  > Seda is a local desktop dictation and meeting-notes utility.
  > - `runFullTrust` is required for: (1) registering a global push-to-talk hotkey (`WH_KEYBOARD_LL`), (2) pasting dictated text into the user's active window (`SendInput` / UI Automation), (3) capturing system audio loopback (WASAPI) during user-initiated meeting recordings, and (4) running the bundled local AI inference server (`llama\llama-server.exe`) on `127.0.0.1`.
  > - First-run Setup downloads open-weight AI model data files (`.bin` and `.gguf` weights only, SHA-256 verified) from Hugging Face / GitHub Releases. No executable code is downloaded at runtime.
  > - All audio, transcripts, and notes stay strictly local on the user's PC.
