# Meow Verge Rev for Arch Linux ARM

The Linux ARM64 development workflow publishes two separate artifacts. It
builds and launch-tests the pinned app and Meow sidecar on an ARM64 runner.
Its Arch job takes that exact checked Debian payload, creates an
`aarch64.pkg.tar.zst` with makepkg in a signature-verified Arch Linux ARM
environment, then installs the result in that disposable environment and
checks both executables' runtime dependencies. It does not rebuild or run
Debian maintainer scripts. CI does not publish a release or AUR entry.

Download `meow-verge-rev-arch-aarch64` from the Actions run, extract it,
verify `sha256sum -c SHA256SUMS`, and install the resulting package with
`sudo pacman -U ./meow-verge-rev-bin-*-aarch64.pkg.tar.zst`. The package does
not start the GUI or enable system proxy or TUN during installation.
