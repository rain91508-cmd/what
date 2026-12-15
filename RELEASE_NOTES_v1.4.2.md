# WHAT v1.4.2

This patch release improves project handling, streamed output, and gate-diagram recovery, with additional regression coverage for recent fixes.

## Improvements and fixes

- Preserve non-build project files when importing or exporting ZIPs while continuing to exclude files under the root `build/` folder.
- Identify text files from their first 1 KiB of content, improving file-panel handling of text and binary files.
- Keep Console output following new streamed output during bursts.
- Make project deletion and refresh ordering reliable, and let folders expand or collapse with a single click.
- Restore gate-diagram data when reopening a saved project.
- Prevent overlapping hover highlights in the project menu.

## Regression coverage

- Add browser regression checkers and shared fixtures, with host-agnostic configuration and setup documentation.
- Add targeted checks for project-menu hover behavior and gate-diagram recovery after reopening a project.

## Validation

The web-client TypeScript check and production build passed using the lockfile dependencies.

## Example package

The release includes `examples_kdb_waves.tar.xz`, containing the KDB and waveform data plus the current `digital-clock.zip` and `picorv32-hello.zip` demo projects.
