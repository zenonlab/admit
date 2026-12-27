# Security

Found a flaw? Please do not open a public issue with its details.

- Write to the author of the last commit: `git log -1 --format=%ae`.
- Say which version (`git rev-parse HEAD`), which system, and the shortest way to see it.

Only the latest commit of `main` is maintained: a fix lands there, with a test that fails without it.
Known flaws of the third-party libraries are looked for before every publication (`stack flaws`).
