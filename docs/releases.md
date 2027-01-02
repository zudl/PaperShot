# Release notes

The changelog is the list of GitHub releases; no `CHANGELOG.md`. For the person who uses the app, read in 20 seconds.

- Title: the version. Then one sentence: what this release gives. Fixes only: say so.
- Sections in this order, empty ones left out:
  1. `## Before you update`: only what the reader must do or loses.
  2. `## New`
  3. `## Changed`
  4. `## Fixed`
  5. `## Server`: for administrators.
- Only what a person notices and would miss. 8 items at most, 120 words at most, `#` and `-` counted. The rest: one item «Smaller fixes.», or nothing.
- One item: one line, the result first, buttons by their names in bold. For one system only: `Windows: …`. A contributor: `(thanks @name)`.
- A security fix comes first: what was possible, in which versions.
- Not: commits, pull requests, refactoring, tests, files, plans, praise, emoji, how it was built.
- Install, server image and verification are added by `.github/workflows/release.yml`: never by hand.

```markdown
Local and Cloud are now named the same everywhere.

## New
- **Library:** clean up local copies that are safe in Cloud.

## Fixed
- Windows: a trimmed recording started one frame late.
```
