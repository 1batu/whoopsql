# Tests

Most tests talk to a real database server on `127.0.0.1`. Only two ports are accepted, and
both servers must be disposable: the tests drop databases, create accounts and change the
global time zone. User `root` must have an empty password.

| Port | Server |
|---|---|
| 3397 (default) | MariaDB 12 |
| 3398 | MySQL 8.4 |

## Start the servers

```sh
docker run -d --name whoopsql-test-mariadb -p 127.0.0.1:3397:3306 \
  -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=yes mariadb:12

docker run -d --name whoopsql-test-mysql -p 127.0.0.1:3398:3306 \
  -e MYSQL_ALLOW_EMPTY_PASSWORD=yes mysql:8.4
```

The first start takes a few seconds before the server accepts connections.

## Run

```sh
cargo test -- --test-threads=1
WHOOPSQL_TEST_PORT=3398 cargo test -- --test-threads=1
```

`--test-threads=1` is required, because the tests share the `_whoopsql` database.

One file, or one test:

```sh
cargo test --test undo_basic -- --test-threads=1
cargo test --test undo_basic aliased -- --test-threads=1
```

`private_server` starts its own MariaDB on port 33971, so it needs `mariadbd`,
`mariadb-install-db` and `openssl` (OpenSSL 3 or newer) on `PATH`.
`statement_rules` needs no server.

Each file that uses the database also has a test called `session_db_modes`. It runs the file
again with no database selected, then with an unrelated one selected.

`mysql8` does nothing on MariaDB.

## Files

| File | Subject |
|---|---|
| `browse_and_filter` | Paging, sorting, filters and search |
| `change_history` | History list, expiry and leftover backups |
| `edit_rows` | Edits made in the table view |
| `export` | SQL and CSV export |
| `http_security` | Host, cookie and header checks, login limit |
| `mysql8` | Behavior found only in MySQL 8 |
| `private_server` | Certificates and socket path |
| `privileges` | Limited accounts and roles |
| `random_undo` | Random writes, each one undone |
| `run_statements` | Running, cancelling and confirming statements |
| `sessions` | Session isolation, expiry and limit |
| `statement_rules` | How statements are classified |
| `tls_and_proxy` | TLS setting and trusted proxy |
| `undo_basic` | Undo of ordinary writes |
| `undo_conflicts` | Undo after someone else changed the data |
| `undo_data_types` | Undo keeps every byte of each type |
| `undo_unavailable` | Writes that cannot be undone |
| `common` | Shared helpers |
