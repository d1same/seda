# Seda Privacy Policy

**Effective date:** December 11, 2026

Seda is a private, local-first voice typing and meeting notes application. By default, your audio, transcripts, notes, vocabulary, and history never leave your device. If you explicitly opt in to OneDrive Sync, Seda syncs your chosen notes directly between your devices and your own Microsoft OneDrive AppFolder.

## What Data Seda Accesses
- **Microphone & system audio:** Used solely on your device to transcribe speech and generate meeting notes while you actively dictate or record a meeting.
- **Focused text box & clipboard (Windows):** Used solely while dictating or running Fix My Text to insert your dictated or corrected text into the active app. Dictated clipboard writes are marked private and excluded from Windows Clipboard History and cloud sync.
- **Active call detection (Windows):** When call detection is enabled, Seda checks Windows' local microphone ConsentStore registry keys, live running process names, and visible browser window titles on your PC to offer meeting notes when a supported call starts. None of this information is stored or transmitted.
- **Local Outlook Calendar (optional, Windows):** When a meeting starts and classic Microsoft Outlook is already open on your PC, Seda queries the current appointment's subject and attendee display names locally via COM so your notes can use real names instead of "Them". A closed Outlook is never launched, and no calendar data leaves your PC.
- **Local storage:** Settings, vocabulary, learned fixes, dictation history, transcripts, and meeting notes are stored locally on your device in `%APPDATA%\Seda` (and downloaded AI model weights in `%LOCALAPPDATA%\SedaModels`). If you choose to export meetings to `Documents\Seda\Meetings` and your Windows Documents folder is backed up to OneDrive, Windows/OneDrive may sync those exported Markdown files to your own OneDrive account.
- **OneDrive Sync (optional, off by default):** If you connect your Microsoft account in Settings, Seda requests `Files.ReadWrite.AppFolder`, `offline_access`, and `User.Read` via OAuth 2.0 PKCE so it can read and write only its own `Apps/Seda` AppFolder in your personal or organizational OneDrive (it cannot access any other files in your OneDrive). OAuth tokens are stored encrypted locally using Windows DPAPI or Android Keystore and are never sent to any Seda server.

## What Data Leaves Your Device
**Seda has no cloud backend, no Seda user accounts, no analytics, no telemetry, and no advertising SDKs.**
- **Default (Sync off):** None of your audio, transcripts, notes, or personal data is ever transmitted to any server.
- **When OneDrive Sync is enabled:** Seda syncs finished meeting notes, transcripts, "My notes", per-meeting Ask chats, personal vocabulary, learned spelling fixes, and custom note templates directly to your own OneDrive AppFolder over HTTPS. **Audio WAV recordings and dictation history are never synced.** If you enable optional **end-to-end encryption**, Seda derives a key from your passphrase using PBKDF2-HMAC-SHA256 (310,000 iterations) and encrypts every synced record locally with AES-256-GCM before upload so OneDrive stores only ciphertext.

## Network Requests
Seda only makes outbound HTTPS requests in these limited cases:
1. **First-run AI model downloads:** Downloads open-weight speech and language model data files (`.bin`, `.gguf`) from Hugging Face (`huggingface.co`) and GitHub Releases (`github.com/d1same/seda-models`), verified locally by SHA-256 checksum. Once downloaded, Seda works 100% offline.
2. **Standalone installer runtime & update checks (non-Store editions only):** Standalone non-Store builds may download the local `llama.cpp` runtime binary (SHA-256 verified) during setup and check GitHub Releases (`github.com/d1same/seda`) for signed updates. In the Microsoft Store edition, the AI engine is bundled directly inside the package and updates are handled solely by the Microsoft Store.
3. **OneDrive Sync (opt-in only):** When you sign in to OneDrive in Settings, Seda communicates directly with Microsoft Entra ID (`login.microsoftonline.com`) for OAuth 2.0 PKCE sign-in/token refresh and Microsoft Graph (`graph.microsoft.com`) to sync files inside your own OneDrive AppFolder.

## Deleting Your Data
You can disconnect OneDrive Sync at any time in Settings (which deletes local OAuth tokens while keeping your local notes), delete synced files directly from your OneDrive `Apps/Seda` folder, delete individual meetings or history entries inside Seda, or remove all local data by uninstalling the app and deleting `%APPDATA%\Seda` and `%LOCALAPPDATA%\SedaModels`.

## Contact
For privacy questions or issues, open an issue at https://github.com/d1same/seda/issues.
