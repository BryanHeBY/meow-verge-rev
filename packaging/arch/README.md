# MeowZ Verge Reg for Arch Linux ARM

The Linux ARM64 development workflow publishes two separate artifacts. It
builds and launch-tests the app and its verified MeowZ release sidecar on an ARM64 runner.
Its Arch job takes that exact checked Debian payload, creates an
`aarch64.pkg.tar.zst` with makepkg in a signature-verified Arch Linux ARM
environment, then installs the result in that disposable environment and
checks runtime dependencies for the app, Meow, and the three service helpers. It does not rebuild or run
Debian maintainer scripts. CI does not publish a release or AUR entry.

Download `meowz-verge-rev-arch-aarch64` from the Actions run, extract it,
verify `sha256sum -c SHA256SUMS`, and install the resulting package with
`sudo pacman -U ./meow-verge-rev-bin-*-aarch64.pkg.tar.zst`. The package does
not start the GUI or enable system proxy or TUN during installation.


The Debian and Arch packages include the Linux service and its on-demand
installer/uninstaller beside the app. The package manager does not register
or start the service, install PolicyKit rules, or grant file capabilities.
Service setup is a separate opt-in action requiring administrator approval.
On upgrade, Debian's postinst and Arch's post_upgrade only refresh the
approved copy of the packaged Meow core if this product's service has
already been registered. This includes the exact older systemd registration
whose daemon resides in `/var/lib/meow-verge-service/bin/`, provided its
existing approved-core store is protected. The hook stages only the core;
it does not rewrite the registration or replace the registered daemon.
They never enable, start, stop, or restart the service or a running core, and
they leave other proxy installations alone. The refreshed core is picked up
at the next explicit activation, not by restarting the running connection.
If core staging fails, the upgrade warns without uninstalling or restarting
anything; repair via the app before the next explicit activation.
Regular builds omit the helpers unless explicitly built and bundled.

CI checks package ownership, permissions, and helper digests. Its Arch
installation rehearsal uses a separate user, mount, PID, IPC, and network
namespace, a disposable filesystem, and a synthetic core. The service
manager is recorded there rather than running systemd; the gate checks the
real private service socket and removal, not actual systemd or TUN operation.
If the runner cannot establish those namespaces, no installer is run and the
artifact records that the lifecycle was not tested.
