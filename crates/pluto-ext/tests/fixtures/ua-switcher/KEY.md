// Demo / first-party signing key for the User Agent Switcher fixture.
//
// The seed is `0102…20` (see scripts/build-ua-switcher-ext.sh). This
// is a TEST key, committed on purpose: the fixture exists so the
// host's tests can load a signed extension, and the host verifies
// signatures — it does not trust this key because it is in the
// tree. Never sign a real third-party extension with this key.
