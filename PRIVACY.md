# Seda Privacy Policy

**Effective date:** December 1, 2026

Seda is a private, local-first voice typing and meeting notes application. Your audio, transcripts, notes, vocabulary, and history never leave your device.

## What Data Seda Accesses
- **Microphone & system audio:** Used solely on your device to transcribe speech and generate meeting notes while you actively dictate or record a meeting.
- **Focused text box & clipboard (Windows):** Used solely while dictating or running Fix My Text to insert your dictated or corrected text into the active app. Dictated clipboard writes are marked private and excluded from Windows Clipboard History and cloud sync.
- **Local storage:** Settings, vocabulary, dictation history, transcripts, and meeting notes are stored locally on your device in your user profile folder.

## What Data Leaves Your Device
**None of your audio, transcripts, notes, or personal data is ever transmitted to any server.** Seda has no user accounts, no cloud backend, no analytics, no telemetry, and no advertising SDKs.

## Network Requests
Seda only makes outbound HTTPS requests in these limited cases:
1. **First-run AI model downloads:** Downloads open-weight speech and language model data files (`.bin`, `.gguf`) from Hugging Face (`huggingface.co`) and GitHub Releases (`github.com/d1same/seda-models`), verified locally by SHA-256 checksum. Once downloaded, Seda works 100% offline.
2. **Standalone update checks (non-Store editions only):** Checks GitHub Releases (`github.com/d1same/seda`) for signed updates. In the Microsoft Store edition, updates are handled solely by the Microsoft Store.

## Deleting Your Data
You can delete individual meetings or history entries at any time inside Seda, or remove all local data by uninstalling the app and deleting its local data folders.

## Contact
For privacy questions or issues, open an issue at https://github.com/d1same/seda/issues.
