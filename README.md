# Skullfeed

Doomscroll productively.

A swipe-based reader for book summaries and research papers, designed for Real Disunity.

## Offline research

Run a query against the locally imported editions with:

```sh
skullfeed --research "your question"
```

The command uses local retrieval and extractive inference only; it makes no network requests. It selects the first matching occurrence in the reader's edition order and prints the completed, attributed result as JSON on stdout. If local retrieval finds nothing, it prints a JSON `no_evidence` result rather than inventing an answer. Completed output and its leased job record are staged idempotently in the app's data directory (`SKULLFEED_DATA_DIR`, `XDG_DATA_HOME/skullfeed`, or `~/.local/share/skullfeed`); staged result files are stored in a private `research-results` directory.

## Opt-in web search (desktop)

```sh
skullfeed --web-search "NASA Earth orbital period"
```

This command sends the supplied query (1–1000 characters) to Exa's public hosted MCP endpoint. It does not open the reader database, send imported text automatically, or change `--research`. Queries are visible in the command line and may appear in shell history. Use only public search terms.

Install system curl 7.84 or newer with HTTPS. The command disables curl configuration, credentials, proxies and redirects. Each invocation initializes MCP, discovers the search tool and requests up to five results once. Each POST has a 20-second curl timeout and a 1 MiB response cap. There are no automatic retries or paid fallback. Throttling (including any reported retry delay) and unavailability go to stderr with a nonzero exit status.

Stdout is JSON with `status` (`results` or `no_evidence`) and `excerpts`. Each excerpt includes the provider, canonical URL, retrieval time when available, and up to 360 characters of provider text. These are search snippets, not verified source quotations or generated answers.

## Draft an answer from imported editions (desktop)

Point Skullfeed at an OpenAI-compatible chat service you trust. Set the port and model name to match your service. If it requires authentication, supply `SKULLFEED_MODEL_TOKEN` through your runtime environment.

```sh
SKULLFEED_MODEL_PORT=8330 SKULLFEED_MODEL=glimmer-1.5 skullfeed --draft "daily rainfall"
```

`--draft` sends the question and up to five matching passages to `http://127.0.0.1:<port>/v1/chat/completions` using system curl. A tunnel can forward that data to a remote machine. Use `--research` to keep everything offline. If local search finds nothing, Skullfeed prints `no_evidence` without contacting the service.

The JSON output separates generated prose (`draft`, `verified: false`) from the passages Skullfeed looked up by citation index (`evidence`). Check whether those passages support the answer before using it. The model can abstain. An incomplete response or invalid citation fails the command. Skullfeed does not publish or save the draft.
