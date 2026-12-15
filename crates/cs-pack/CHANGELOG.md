# cs-pack changelog

Format and public-interface changes (ARCH-012).

## Unreleased

- A package records, per kind, the highest format version among its assets (PKG-051, Q-1868): each asset's own
  version is the lowest that expresses it (a plug's from its validator: 4 when skeletal, else 3; a table's from its
  header), and every asset of a kind gets the kind's highest. Tables keep each its own version, as before. A
  package without a skeletal plug records plug 3, so it builds as before plug format 4; one with a skeletal plug
  records plug 4 on all its plugs. Hot reload's one-file compile (`dev::compile_file`, ENG-085) records
  the file's own version.

- `build_package` and `compose_release` without a sink (`progress: None`) print their warnings to standard error,
  as `load_folder_with(.., None)` and the command line do, instead of dropping them (ENG-164). With a sink nothing
  changes.

- `compose_release` and `load_folder_with` with a sink send the profile's own load warnings (a quest without a step
  1, for one) to `ProgressSink::diagnostic` as `warning: <message>`, as their other warnings go, instead of standard
  error (ENG-164). Without a sink the profile still prints them to standard error. `cs-pack release` now shows such a
  line with the `warning: ` prefix of its other warnings.

- Add a public library API for packing in process (ENG-164): `build_package(&BuildOptions) -> Result<BuildReport,
  PackError>` builds a package from a folder package (PKG-080) and `compose_release(&ReleaseOptions) ->
  Result<ReleaseReport, PackError>` composes an unsigned release with its realm, channel, number, created time and
  packages, as `cs-pack build` and `cs-pack release` do. Options are `new` plus public fields; progress and warnings go
  to an optional `ProgressSink`, and the library prints nothing. Also public: `PackageSpec`, `Phase`, `PackError`
  and `API_VERSION`, the engine crate version. The `cs-pack` binary uses this API; its commands, output and exit
  codes are unchanged.
