# Meow Verge Linux service
Based on clash-verge-service-ipc 2.8.2, commit
3e06ff153e9cb19ae20e0a61f861b371d3f7b2aa from
https://github.com/clash-verge-rev/clash-verge-service-ipc.

This GPL-3.0-licensed vendored source is used by both the application IPC client
and the opt-in Linux package helpers. This fork uses a separate service identity
and stages the pinned Meow core. Never point this client at the upstream service.
Normal desktop packages without the three native helpers run the Meow sidecar.
