# crmg: people from outside

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

The piece of the CRM family (the `g` letter) that brings people in as JSContact cards (RFC 9553). It only reads.

| Part | What it is |
|---|---|
| `vcards`, `for_each_card` | vCard 2.1, 3.0 and 4.0 from a text or file, all at once or one card at a time, each with its original text and where it is |
| `carddav` | any CardDAV server (RFC 6352): discovery, address books, cards with their etags, changes since a sync token (RFC 6578). Its HTTP client refuses every method that could write |

## Where the password goes

| Rule | Detail |
|---|---|
| One place | the scheme, host and port of the configured address. Every request passes one check, so this covers discovery (`/.well-known/carddav`), redirects and addresses in answers |
| Further hosts | only those in `Options::also`, as `host` or `host:port`, with the scheme of the configured address. Providers that hand over to numbered hosts need them |
| Paths | asked of the host whose answer named them: after a permitted redirect to a further host, that one |
| Anywhere else | an error that names the host; nothing is sent there |
| Encryption | plain `http` to this machine (loopback) only |

## Limits

| Limit | Default |
|---|---|
| to open a connection | 20 s |
| from a request to the last byte of its answer | 120 s |
| size of one answer | 64 MiB |
| cards and bytes of card text of a book | set by the caller of `read_each`; what was left is counted |

Every card the server lists comes back or is named in `missing`.

## vCard input

The input is cut into single cards before the converter sees it, one card at a time.

| Input | What happens |
|---|---|
| a card without `END`, or with a component nested inside | refused |
| a card over 4 MiB or 50,000 lines | refused |
| text outside a card, a line that is no property | left out |
| a card embedded in an `AGENT:` (vCard 2.1) | the outer card is kept, the embedded one named |
| text that is not UTF-8 | read as Latin-1 |
| a property whose value is not found in the card | named |

Everything in that table is listed in `Read::lost` with kind, count and line numbers. The original text of every card is kept in `Read::originals` (with `for_each_card`: handed out with the card). What JSContact has no member for is in the card's `vCard` member. The check for a missing value looks for it anywhere in the card, so for very short values it can be satisfied by another property.

## Build

```sh
cargo test --locked
cargo test --release --locked --test it a_file_of_50_mb -- --ignored --nocapture
```

The 50 MB measurement takes cards one at a time; with `CRMG_KEEP=1` it keeps all of them.

The test on a real server needs `CRMG_TEST_STALWART` (the server program) and `CRMG_TEST_STALWART_CLI`; without them it says that it is skipped.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception. See `LICENSE.md` and `LICENSES/`.
