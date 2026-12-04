# The command line

`gammity` is one binary. `gammity --help` lists the commands by what you use them for, and every command has its own
`--help` with examples and a link to the docs page.

```text
$ gammity --help
The open-source TV headend

Usage: gammity <COMMAND>

Run
  run            Run the server with the given configuration file
  init           Write a starter configuration file

Configure
  check          Validate a configuration file
  schema         Print the JSON schema of the configuration file
  import         Convert another restreamer's config (Cesbo Astra) to gammity
  hash-password  Hash a password for use in the configuration file
  token          Create API tokens; sign viewer tokens and manage their keys
  user           Unlock a dashboard user (edits the config file)
  tls            Get and renew Let's Encrypt certificates
  models         Download the text-recognition models for DVB subtitles (optional)

Operate
  status         Show whether gammity runs, and what it serves
  restart        Restart the service and wait until it is healthy
  reload         Re-read the config file without restarting
  cluster        Show the cluster this gammity belongs to
  capture        Record what a stream receives or sends

Diagnose
  doctor         Check the host: network settings, Let's Encrypt readiness
  version        Print the version, commit and build date

Tools
  ts             Repair and retime transport stream files

Install and update
  service        Install gammity as a systemd service
  update         Update gammity to the latest release, or roll back
```

A wrong value shows what is allowed and an example:

```text
$ gammity token create --name ci --role boss
error: invalid value 'boss' for '--role <ROLE>'
  [possible values: admin, operator, observer, stream]

Example:
  gammity token create --name ci --role operator

Docs: https://gammity.com/docs/api#authentication
```

## Output style

The commands that people run by hand (`check`, `update`, `status`, `restart`, `reload`, `doctor`, `models`, `import`,
`token`, `user`, `version`) print a title, a checklist and a docs link. On a terminal the output has colours and
check marks (`✓` fine, `⚠` look at it, `✗` wrong), and the docs links are clickable. With `NO_COLOR` set, `TERM=dumb`
or when the output is piped it is plain ASCII (`[ok]`, `[warn]`, `[fail]`) without escape codes, so scripts can read it.

Machine-readable output never changes with the style: `schema`, `status --json`, `doctor net --json`, `cluster status
--json`, `import --report-format json`, the JSON entry of `token create`, and every exit code.

## `gammity version`

```text
$ gammity version
gammity 0.7.0
  commit  0123456789ab
  built   2026-12-03
  target  x86_64-unknown-linux-musl
```

The first line is always `gammity <version>`. When the output is not a terminal (a pipe or a file) only that line
is printed, so scripts and older updaters can compare it whole; `gammity version --verbose` adds the build lines there
too. The commit has `-dirty` when the binary was built from a tree with
changes, and is `unknown` for a build without a git checkout (set `GAMMITY_COMMIT` and `SOURCE_DATE_EPOCH` for those).

## `gammity check`

Validates a config file. Exit code 0 when it is usable (warnings allowed), 1 when it is not.

```text
$ gammity check /etc/gammity/gammity.json
gammity check

  /etc/gammity/gammity.json

  ✓ valid · 24 streams · 3 warnings

  Warnings
    ⚠ streams[3].inputs[0]: url option `x` is ignored
    ⚠ streams[4].inputs[0]: no signal slate
      Docs: https://gammity.com/docs/inputs
    ⚠ settings.subtitles.ocr: the OCR models are missing
      Docs: https://gammity.com/docs/subtitles
```

Every finding is listed by its path in the file, grouped by severity, with a link to the page of its section. When the
file is not usable the whole report goes to stderr and the exit code is 1. `--verbose` also lists every input as gammity
understands it after URL options are applied (secrets hidden).

## `gammity config convert-nodes`

Writes the other servers of a config in the `nodes` spelling: the entries of `link.upstreams`, `link.peers`,
`cluster.nodes` and `ui.servers` become entries of `nodes[]` (relations `upstream`, `downstream`, `neighbor` and
`managed`), and a mirror rule that is the only one of its upstream becomes the `take` of that upstream. Without
`--write` it only prints what would change, as a unified diff; with `--write` it writes the file atomically and keeps
the old one as `<name>.bak`.

```text
$ gammity config convert-nodes -c /etc/gammity/gammity.json
$ gammity config convert-nodes -c /etc/gammity/gammity.json --write
```

Nothing is lost: gammity checks that the converted config resolves to exactly the same peers, upstreams, mirror rules,
cluster nodes and dashboard servers before it writes, and converting a converted file changes nothing. Secrets are
moved as written (`${env:NAME}` references stay references) and are hidden in the diff. What stays where it is is
listed with the reason: a mirror rule that the cluster shares, that applies to other nodes, or that shares its
upstreams with another rule. Exit code 0 when the config was converted (or had nothing to convert), 1 when it could
not be.

## `gammity doctor`

`doctor net` checks the host's network settings against what the datapath wants, `doctor tls` what Let's Encrypt needs.
Both print a checklist; every finding that is not fine says why, how to fix it and links to the page about it. Nothing is
changed. Exit codes: [doctor net](perf.md#tuning-guide-gammity-doctor-net) (0, 1 with `--strict` for warnings, 2 for a
critical item) and `doctor tls` (1 when a check failed). See also [`gammity doctor tls`](tls.md#gammity-doctor-tls).

## `gammity models`

Also available as `gammity ocr`. Downloads the text-recognition models gammity needs to turn DVB picture subtitles into
text subtitles (WebVTT for HLS and DASH). Only needed if you use that. See [OCR of DVB
subtitles](subtitles.md#ocr-of-dvb-subtitles).

Without `-c` and `--dir` the config is found the way `gammity status` finds it: the `-c` of the systemd unit, else
`/etc/gammity/gammity.json`. The command says which directory it uses.

```text
$ gammity models status
gammity models status

  Models  /var/lib/gammity/models
  Config  /etc/gammity/gammity.json (the config of the systemd unit)

  ✓ text detection    text-detection-ssfbcj81.onnx  2.5 MB, checksum ok
  ✗ text recognition  text-rec-checkpoint-s52qdbqt.onnx  missing

  ⚠ OCR subtitles are in use (2 streams read DVB subtitles (news, sport)) but the models are missing.

  Fix  gammity models fetch
```

When no stream uses OCR subtitles it says so ("No stream uses OCR subtitles; the models are not needed."). The exit code
is 1 when a model file is missing or damaged. `fetch` shows each model as it is checked or downloaded, verifies the
SHA-256 and ends with what to do next.

## `gammity token`

`gammity token create --name ci --role operator` prints the token once on stderr and the `api_tokens` entry (only the
hash) as JSON on stdout. The roles are `admin`, `operator`, `observer` and `stream`; `--help` explains each.

[Signed viewer tokens](viewer-tokens.md):

- `gammity token sign -c <config> [--backend <id>] [--viewer <id>] [--stream <id>]... [--ttl <s>] [--ip <addr>]
  [--max-streams <n>] [--jti <id>]` signs a token with the signing key of a `signed` backend of the config and prints it
  on stdout (key, token id and expiry on stderr). Without `--backend` the config must have exactly one.
- `gammity token keygen [--alg hs256|ed25519] [--kid <id>]` prints a new key as a `keys` entry (with its secret) on
  stdout.
- `gammity token rotate -c <config> [--backend <id>] [--alg ...] [--overlap <s>]` rotates the keys in the config file:
  a new key signs, the previous keys keep checking tokens for the overlap (default a day).

## `gammity user`

For a user who is locked out, on the server itself: `gammity user reset-password <name> -c <config>` gives a new random
password (printed once, line `New password of '<name>': ...`) that must be changed at the next login, and
`gammity user reset-2fa <name> -c <config>` turns off two-factor authentication. See [the API](api.md#authentication).

## `gammity capture`

`gammity capture start|list|download|stop|delete` record what an input receives or an output sends, as a pcap or `.ts`
file, through the API of the running gammity (`-c <config>`, `--url`, `--token` or `GAMMITY_TOKEN`; an operator token).
See [packet-capture.md](packet-capture.md).

## `gammity ts`

`gammity ts fix`, `resync` and `retime` repair and retime transport stream files: continuity counters and broken packets,
188, 192 and 204-byte packets, PCR, PTS and DTS. They read one file and write another. See [ts-tools.md](ts-tools.md).

## `gammity import`

`gammity import astra astra.conf -o gammity.json` prints the new config to stdout (or `-o`) and a report on stderr:
what was not converted, what needs a look and notes, with the next step. See [Importing](import.md).
