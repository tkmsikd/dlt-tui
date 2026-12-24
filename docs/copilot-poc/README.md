# DLT incident analysis with Copilot

This exercise uses fictional data in dlt-tui's text export format. The files
are not binary DLT captures and do not need to be opened in the TUI.

1. Open a fresh VS Code Copilot Chat for each case. Keep the workspace closed
   or use an empty workspace so Copilot cannot search for the answer key.
2. Attach [prompt.md](prompt.md), [UI](logs/ui.txt), [MediaService](logs/media.txt),
   and exactly one AudioBackend file from the table. Ask Copilot to follow
   the attached prompt and analyze only the attached logs.
3. Use the same model and chat mode across cases. Compare the answers with
   [answer-key.md](answer-key.md) after all three runs.

| Case | AudioBackend file |
| --- | --- |
| Matching request ID | [audio.txt](logs/audio.txt) |
| Missing request ID | [audio-no-id.txt](logs/audio-no-id.txt) |
| Different request ID | [audio-other-request.txt](logs/audio-other-request.txt) |

All sample timestamps use one shared clock. In real captures, do not assume
cross-file timestamps are comparable without checking their clock domains.
