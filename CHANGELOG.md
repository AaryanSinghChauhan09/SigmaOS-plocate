# Changelog

## Unreleased

### Added

- Implement real updatedb scan, persistence, and locate/updatedb CLI (2026-12-07, `b4b2601`)
- initial plocate component (2026-12-06, `4e8124e`)

### Fixed

- --help/-h print usage without requiring a locate backend (2026-12-15, `ee74eae`)
- --help prints usage to stdout and exits 0 (2026-12-15, `833663d`)
- mutex poison recovery + wpa_cli lookup fail-fast (2026-12-08, `cedaff1`)

### Changed

- tools-sigmaos.sh: replace stub with working interconnect tool (2026-12-08, `a62c5ad`)
- Update wiki: Standardize format with AAA pattern, principles, architecture (2026-11-22, `0739163`)
