# Working on oxiarch

Run the repository commands through Just. Use `just setup` to fetch dependencies,
`just check` for static checks, and `just verify` for the complete verification.

Keep the library usable without default features. Keep the CLI and analysis
read-only. Use synthetic workspaces and migrations in tests. Add a regression
test for changes to rule behavior and update the rule reference in the README.
