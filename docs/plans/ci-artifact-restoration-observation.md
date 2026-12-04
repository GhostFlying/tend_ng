# Verify the artifact restoration receipt after same-host handoff

## Goal

Main CI can observe the restored file after its atomic rename while SQLite still records it as unavailable. The Server syncs the directory and commits the availability flag before replying to the upload.

## Change

In the existing artifact-replacement scenario, retain the byte comparison and wait for the original producing Runner and available flag together before checking for a single notification. Preserve both incremental and full restoration checks.

## Verification

Run the artifact-replacement scenario against the original Server, Runner and CLI in an offline devcontainer, then run the existing PR checks. The change is limited to the end-to-end fixture.
