# Skullfeed

Doomscroll productively.

A swipe-based reader for book summaries and research papers, designed for Real Disunity.

## Offline research

Run a query against the locally imported editions with:

```sh
skullfeed --research "your question"
```

The command uses local retrieval and extractive inference only; it makes no network requests. It selects the first matching occurrence in the reader's edition order and prints the completed, attributed result as JSON on stdout. If local retrieval finds nothing, it prints a JSON `no_evidence` result rather than inventing an answer. Completed output and its leased job record are staged idempotently in the app's data directory (`SKULLFEED_DATA_DIR`, `XDG_DATA_HOME/skullfeed`, or `~/.local/share/skullfeed`); staged result files are stored in a private `research-results` directory.
