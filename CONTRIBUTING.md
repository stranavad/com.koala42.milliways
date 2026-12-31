# Contributing

A small tool that we use ourselves. Fixes are welcome. For anything bigger please open an issue first:
we say no to much, to keep it small and calm. Answers can take a while.

- `CLAUDE.md` says where things are and which rules hold, for people as much as for AI agents.
  `docs/SPEC.md` is the intended behavior and changes together with it.
- Run `dev/check.sh` before every commit. It needs `sshd` on the computer.
- Every change of behavior has a test, every fixed bug one that failed before.
- After interface changes run `dev/visual/run.sh` (macOS), look at the screenshots and add them to the
  pull request.
- No real server names, addresses, keys or passwords in code, tests, screenshots or issues.
- Security problems: see `SECURITY.md`, not the issues.

Contributions are accepted under the license of the project, AGPL-3.0-or-later. Only send what you
have the right to give under it.
