// Demo signing key for the Pluto Archiver fixture.
//
// The seed is `0102…20` (see scripts/build-archiver-ext.sh). This
// is a TEST key, committed on purpose: the fixture exists so the
// host's tests can load a signed extension, and the host verifies
// signatures — it does not trust this key because it is in the
// tree. Never sign a real extension with this key.
