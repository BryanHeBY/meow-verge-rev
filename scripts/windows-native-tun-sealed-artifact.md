# Windows x64 native TUN test archive

The private replay handoff is opt-in on isolated Windows native TUN test refs.
Supply only the base64 DER SPKI RSA public key from the authorized replay
operator. Do not supply a private key, change a repository secret, or use a
signing key. The verifier checks the actual NSIS contents, records the exact
core hash used in the subsequent installed-package smoke, and uploads only the
recipient-encrypted installer before the smoke starts. Selecting this handoff
suppresses plaintext NSIS uploads for that x64 native test; normal builds and
other platform outputs are unchanged.

The file starts with ASCII `MVR-TUN-SEALED-V1\n`, then the unsigned big-endian
16-bit wrapped-key length, a 12-byte nonce and the RSA-OAEP-SHA-256 wrapped
32-byte AES key. Authenticate these complete header bytes as AAD. The next
16 bytes hold the GCM authentication tag; the remaining bytes are AES-256-GCM
ciphertext. The authenticated plaintext contains a big-endian 32-bit metadata
length, UTF-8 JSON metadata and the exact NSIS bytes. Reject invalid or
unauthenticated data before writing installer bytes and verify the installer
SHA-256 from the metadata. Independently verify the Actions run/ref/artifact
and its outer digest, and compare the installed core hash before launching it.
Only the intended authorized private host may decrypt or stage the installer.

This smoke checks traffic through its own synthetic /32, not the product's
global or split default route installation.
