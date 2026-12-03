# Releasing MeowZ Verge Reg

The desktop app and MeowZ engine have independent versions. Use
`pnpm release-version X.Y.Z` to update the desktop manifests and lockfile
together, then add a matching `## vX.Y.Z` entry to `Changelog.md`. Describe user
changes, any migration from earlier packages, and platform requirements.

1. Run **MeowZ Verge Reg Release** manually on the candidate ref to build preview
   installers. Review the exact installers, including configuration migration,
   system proxy recovery, TUN, and the in-app core update path. Windows release
   packages use the current-user NSIS installer.
2. Once the candidate is on the default branch and **Frontend Check** and
   **Contract Parity** have passed for its exact commit, tag that SHA with an
   annotated `vX.Y.Z` tag and push the tag. The tag workflow verifies those
   checks and runs native Linux ARM64 service, TUN, and Debian upgrade tests.
3. Review the draft. Verify the platform installers against `SHA256SUMS` and
   check the bundled kernel and source SHA in `build-info.json`. Verify the
   Windows and macOS installation paths on their respective platforms before
   publishing the draft.

Each run reads the latest stable MeowZ version once before starting package
jobs. Re-run failed jobs on the original tag run so successful jobs and their
selected core version are reused. Review an existing draft before replacing any
of its files. macOS signing and notarization use the repository's Apple signing
secrets when configured.
