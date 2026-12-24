<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/logo-dark.svg">
    <img src="docs/media/logo-light.svg" alt="WhoopSQL" width="240">
  </picture>
</h1>

WhoopSQL is an open source admin tool for MySQL and MariaDB. Deletes, updates and dropped tables can be undone, and it tells you first when one can't.

<!-- Once the website is published, add here: [Try it in your browser](https://1batu.github.io/whoopsql/) with sample data, nothing to install. -->
[Türkçe](README.tr.md)

![All 48,200 rows are deleted from the orders table, then Undo brings them back](docs/media/undo.gif)

## Why

Sooner or later someone runs a `DELETE` without its `WHERE`. Restoring last night's backup for that is slow, and it loses everything that happened since.

WhoopSQL keeps the old rows before it changes them, so you can take back that one change and nothing else.

## Quick start

There is no published image yet, so you build it once. You need Git and Docker.

```sh
git clone https://github.com/1batu/whoopsql.git
cd whoopsql
docker build -t whoopsql:local .
docker run --rm -p 127.0.0.1:8306:8306 whoopsql:local
```

Open the link it prints. It works once. Then log in with your own database account.

If the database runs on the same computer, its address from inside the container is `host.docker.internal`. On Linux, add `--add-host host.docker.internal:host-gateway` to the last command. The database must also accept connections from Docker's network.

No database at hand? The [install guide](docs/install/README.md#just-trying-it) starts one next to it, away from your real data.

## How undo works

1. You run a delete or an update. WhoopSQL first copies those rows into `_whoopsql`, a database on your own server.
2. When you press Undo, the rows go back as they were. A dropped or emptied table is kept whole and comes back the same way.
3. If someone has changed one of those rows since, WhoopSQL does not write over them. It shows you which rows, and you decide.

Copies are kept for 7 days and take up space on your database server.

### What it can't undo

- Changes to tables that have no primary key, or that have triggers
- Changes that also delete or change rows in linked tables
- Emptying or dropping a table that is linked to others
- `INSERT`, `CREATE` and `ALTER` that you type as SQL
- Anything changed outside WhoopSQL
- Changes older than 7 days

There are a few rarer cases, such as a `WHERE` that contains another query. When a command can't be undone, you see the reason before it runs and have to confirm it.

**It does not replace a backup.** The copies stay on the same server, so keep making your normal backups.

## What else it does

**Edit in the table.** Change cells, add rows, delete rows. You see the SQL before anything is written, and it is all written in one transaction.

![Three changes and the SQL that will be written for them](docs/media/edit-en-light.webp)

**See who changed what.** The history lists every change made through WhoopSQL, with the database account that made it and the old values.

![The history, with the old prices of a change to eight products](docs/media/history-en-light.webp)

**Find rows without a query.** Filter by any column, sort, search the whole table, and export the result as CSV, JSON or SQL.

It is in English and Turkish, with a light and a dark theme.

It does not import files, manage accounts or design tables. If you need those, phpMyAdmin does them, and the two can work side by side.

## Size

The image is about 6 MB compressed (ARM). It uses about 1.5 MB of memory when idle and about 2 MB while working. Tried with MySQL 8.4 and MariaDB 12.

## Security

- It listens only on your own computer unless you change that.
- Without a page password, it opens only with a link that works once. On a server, set a password.
- After that, everyone logs in with their own database account, and that account decides what they can do. WhoopSQL does not store database passwords.
- The connection to the database can be encrypted, and the certificate checked.
- **Anyone whose account can read `_whoopsql` can read the old rows in it**, whichever database they came from.

## Install on a server

The [install guide](docs/install/README.md) has three ways: over SSH for one person, with a domain and HTTPS for a team, and without Docker. It also covers updating, removing and all the settings.

## Build from source

You need Node.js 22, a current Rust, a C compiler and CMake.

```sh
cd ui
npm ci
npm run build
cd ..
cargo build --release
./target/release/whoopsql
```

To work on the interface alone, run `npm run dev` in `ui`. It uses sample data and needs no server.

## Contributing

Found a bug? Open an issue with the command you ran and what you expected. For a larger change, open an issue first so we can talk about it. [tests/README.md](tests/README.md) explains how to run the tests. They need a throwaway database server, never your own.

## License

[MIT](LICENSE)
