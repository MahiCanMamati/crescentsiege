# cs-pack changelog

Format and public-interface changes (ARCH-012).

## Unreleased

- Add a public library API for packing in process (ENG-164): `build_package(&BuildOptions) -> Result<BuildReport,
  PackError>` builds a package from a folder package (PKG-080) and `compose_release(&ReleaseOptions) ->
  Result<ReleaseReport, PackError>` composes an unsigned release with its realm, channel, number, created time and
  packages, as `cs-pack build` and `cs-pack release` do. Options are `new` plus public fields; progress and warnings go
  to an optional `ProgressSink`, and the library prints nothing. Also public: `PackageSpec`, `Phase`, `PackError`
  and `API_VERSION`, the engine crate version. The `cs-pack` binary uses this API; its commands, output and exit
  codes are unchanged.
