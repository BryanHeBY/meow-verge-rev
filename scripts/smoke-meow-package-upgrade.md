# Linux native package-upgrade gate

Dispatch the **Linux ARM64 development validation** workflow with
**native_upgrade_smoke** enabled. The Debian and Arch artifacts include
separate upgrade receipts when selected; native prerequisites are mandatory
and a missing upgrade receipt fails the job.

The fixture cold-installs the actual candidate, checking for no registration
or enablement. It then installs a lower-version synthetic package using the
same native package manager and retains all four trusted non-core
executables (app, service, installer and uninstaller) with a distinct
inert core (native sleep). The real helper
stages those old bytes. The candidate package alone must refresh the
approved core without replacing the running old inode, altering the unit
or registered daemon, or invoking the service manager. It checks both the
historical `bin/` and current `install/` systemd layouts, and replays the
historical upgrade to verify that an unchanged approved inode stays put.
Only afterwards does the fixture explicitly start the
private service and packaged app to verify a live controller and
the digest of the service-owned process's opened /proc executable. Debian
checks the service-mode page using the existing WebKit driver; Arch verifies
an actual visible X11 window owned by the packaged process, then uses the
same service-parent and private-controller checks without WebKitWebDriver.

This checks package transaction hooks and the next service-mode launch,
not migration from a specific historical release or an actual running old
Meow tunnel. No host settings, system D-Bus, egress, external DNS, or TUN
are used. The standalone native GUI/service TUN gate remains separate.
