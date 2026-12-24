# Demo / first-party signing key for Contrast Lab.

The seed is `0102…20` (see scripts/build-contrast-lab-ext.sh).
This is a TEST key, committed on purpose: the bundle exists so
the host can load a signed first-party extension, and the host
verifies signatures — it does not trust this key because it is
in the tree. Never sign a real third-party extension with it.
