# DLT incident analysis with Copilot

This exercise uses fictional data in dlt-tui's text export format. The files
are not binary DLT captures and do not need to be opened in the TUI.

1. Open VS Code Copilot Chat. Attach [prompt.md](prompt.md) and these three
   files: [UI](logs/ui.txt), [MediaService](logs/media.txt), and
   [AudioBackend](logs/audio.txt).
2. Ask Copilot to analyze only the attached files. Keep the workspace closed
   or use an empty workspace so Copilot cannot search for the answer key.
3. Compare the answer with [answer-key.md](answer-key.md).
4. Repeat in a fresh chat, substituting [audio-no-id.txt](logs/audio-no-id.txt)
   for audio.txt. Keep the two AudioBackend variants out of the same chat.

All sample timestamps use one shared clock. In real captures, do not assume
cross-file timestamps are comparable without checking their clock domains.
