# Contributing

Bug reports: say what you did, what you expected and what happened, with system version, number of monitors and their scale. No private content in screenshots, please.

Changes:

1. For anything larger than a fix, open an issue first. The app stays small on purpose: few clicks, one row of tools, no feature that needs an explanation.
2. Read the document of the part you change: [client](docs/client.md), [hotkeys](docs/hotkeys.md), [server](docs/server.md). Change it in the same pull request when a fact in it changes.
3. `scripts/gate.sh client server` must pass ([how to build](BUILDING.md)).
4. A test belongs where a mistake would silently lose work, show redacted pixels, send something to the wrong place or let a stranger in. Not every line needs one.
5. Comments in the code only for a reason the code cannot show.

Accepted patches are committed to `master` under the name of the project and credited in the notes of the next release; the pull request is closed then.

By contributing you agree that your work is published under the [licence](LICENSE) of the project.
