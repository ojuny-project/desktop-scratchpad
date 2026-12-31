# desktop-scratchpad CI targets

`ci/build` aggregates every derivation in `packages.<system>`.
`ci/checks` runs the checks exposed by the main flake.

Every target flake exposes one job per system: `hydraJobs.<system>.full`.

## Lock file

`ci/<target>/flake.lock` is generated once with `nix flake lock` inside the
target directory. It locks `target` to `path:../..` with no `narHash`, `rev` or
`lastModified`, so a parent source change stays visible without a lock update.
Do not run `nix flake update` and do not edit the lock.
