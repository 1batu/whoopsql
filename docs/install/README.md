# Install WhoopSQL on your server

[Türkçe](README.tr.md)

WhoopSQL is one small program. It opens a web page, and from there you log in to your MySQL or MariaDB with your own database account. Pick one of three ways:

| | For whom | Reachable from the internet |
|---|---|---|
| [1. SSH tunnel](#1-just-you-over-ssh) | One person with a server. **Start here if unsure.** | No |
| [2. Domain and HTTPS](#2-a-team-with-a-domain-and-https) | A team or company | Yes, or only from your office or VPN |
| [3. Without Docker](#3-without-docker-systemd-and-nginx) | You already run nginx | Yes, or only from your office or VPN |

**It will not work on shared hosting or cPanel** unless your provider lets you keep a program of your own running. You need a server where you have root.

Tried with MySQL 8.4 and MariaDB 12.0.

## Before you start

You need a Linux server with `git`, `openssl` and Docker with Compose v2 (`docker compose version` should answer). Way 3 needs Docker only to build the program, and that can happen on another computer.

### Get WhoopSQL

There is no published image yet, so build it once:

```sh
git clone https://github.com/1batu/whoopsql.git
cd whoopsql
docker build -t whoopsql:local .
cd deploy
```

The build is much heavier than the program itself. If your server is small, build on your own computer and send the image over. Add `--platform linux/amd64` to the build if your computer is ARM and the server is not.

```sh
docker save whoopsql:local | ssh user@server docker load
```

Once `ghcr.io/1batu/whoopsql` is published you can skip the build and leave out the `WHOOPSQL_IMAGE` line below.

### Create a database account

Do not log in as root every day. In `deploy/`, this creates an account named `whoopsql` that can use one database, with undo. Replace `shop` with your database.

```sh
DB_PASS=$(openssl rand -hex 24)
sed "s/__DATABASE__/shop/; s/__HOST__/127.0.0.1/; s/__PASSWORD__/$DB_PASS/" grants.sql | sudo mysql
echo "$DB_PASS"
```

Save the printed password in your password manager. WhoopSQL never stores it, you type it when you connect.

- On newer MariaDB the command is `sudo mariadb`.
- If root has a password, run `sudo mysql -p` first to see that it works, then end the line with `| mysql -u root -p`.
- Database in a Docker container: use `%` instead of `127.0.0.1`, and replace `sudo mysql` with `docker exec -i -e MYSQL_PWD CONTAINER mysql -uroot` (`mariadb` in MariaDB images) after `read -rs MYSQL_PWD; export MYSQL_PWD`. Publish its port to the server only, as `127.0.0.1:3306:3306`.

[`grants.sql`](../../deploy/grants.sql) also has examples for several databases and for a read only account.

## 1. Just you, over SSH

WhoopSQL listens on the server's own `127.0.0.1`. No port is opened to the internet, and SSH does the encryption.

On the server, in `deploy/`:

```sh
openssl rand -hex 24 | sudo install -D -m 400 -o 65532 -g 65532 /dev/stdin secrets/whoopsql_password
echo 'WHOOPSQL_IMAGE=whoopsql:local' > .env
docker compose up -d
sudo cat secrets/whoopsql_password
```

The last line prints the password of the WhoopSQL page. The file belongs to user 65532 because that is who runs inside the container.

**Check:** `docker compose ps` shows `healthy` after a few seconds.

On your own computer:

```sh
ssh -N -L 8306:127.0.0.1:8306 user@server
```

Leave it running and open <http://localhost:8306>. Enter the page password, then the `whoopsql` database account.

Database on another port or under another account name? Put `WHOOPSQL_DB_PORT=3307` or `WHOOPSQL_DB_USER=name` in `.env` and run `docker compose up -d` again.

## 2. A team, with a domain and HTTPS

Everything in way 1, plus [Caddy](https://caddyserver.com), which gets and renews the certificate by itself.

You need a domain name that points to the server, and ports 80 and 443 open and not used by another web server. If you already run nginx, use its [site file](#nginx) instead.

```sh
openssl rand -hex 24 | sudo install -D -m 400 -o 65532 -g 65532 /dev/stdin secrets/whoopsql_password
cat > .env <<'END'
WHOOPSQL_IMAGE=whoopsql:local
WHOOPSQL_DOMAIN=sql.example.com
COMPOSE_FILE=compose.yaml:compose.https.yaml
END
docker compose up -d
sudo cat secrets/whoopsql_password
```

Set your own domain in `.env`. The `COMPOSE_FILE` line makes every later `docker compose` command use both files.

**Check:** `curl https://sql.example.com/health` prints `ok`. If not, `docker compose logs caddy` says why.

What protects you here:

- **Two logins.** The page password is shared by the team. After it, each person logs in with their own database account, and that account decides what they can do. Give each person their own, so the history shows who did what.
- **One database server only.** `WHOOPSQL_DB_LOCK` is on, so nobody can use the page to reach other machines in your network.
- **Wrong passwords.** Five wrong page passwords in a minute block that visitor for up to a minute.

**Better: do not show it to the whole internet.** Uncomment two lines in `Caddyfile` to let in only your office or VPN address, then run `docker compose restart caddy`. Leave ports 80 and 443 open in the firewall, the certificate needs them.

If your company has single sign-on, you can put a login proxy in front of WhoopSQL. WhoopSQL does not know about it and still asks for its own password. We have not tested any such product.

**Anyone whose account can read `_whoopsql` can see old rows of every database changed through WhoopSQL.** See [Undo data](#undo-data).

## 3. Without Docker, systemd and nginx

The program is a single file with no dependencies. Take it out of the image you built:

```sh
docker create --name whoopsql-copy whoopsql:local
docker cp whoopsql-copy:/whoopsql ./whoopsql
docker rm whoopsql-copy
```

Copy it and the `deploy` folder to the server if you built elsewhere. On the server, in `deploy/`:

```sh
sudo install -m 755 whoopsql /usr/local/bin/whoopsql
openssl rand -hex 24 | sudo install -D -m 600 /dev/stdin /etc/whoopsql/password
sudo tee /etc/whoopsql/whoopsql.env >/dev/null <<'END'
WHOOPSQL_DB_HOST=127.0.0.1
WHOOPSQL_DB_USER=whoopsql
WHOOPSQL_DB_LOCK=1
WHOOPSQL_ALLOWED_HOSTS=sql.example.com,localhost
WHOOPSQL_SECURE_COOKIE=1
WHOOPSQL_TRUSTED_PROXY=127.0.0.1
END
sudo install -m 644 whoopsql.service /etc/systemd/system/whoopsql.service
sudo systemctl daemon-reload
sudo systemctl enable --now whoopsql
sudo cat /etc/whoopsql/password
```

**Check:** `systemctl status whoopsql` shows `active`, and `curl http://127.0.0.1:8306/health` prints `ok`.

Using it alone over SSH? Leave out the last three lines of `whoopsql.env` and stop here. The tunnel from way 1 works the same.

<a id="nginx"></a>
### nginx

[`nginx.conf`](../../deploy/nginx.conf) is a complete site. Set your domain and certificate paths in it. Any certificate works, for example one from certbot.

```sh
sudo cp nginx.conf /etc/nginx/conf.d/whoopsql.conf
sudo nginx -t && sudo systemctl reload nginx
```

**Check:** `curl https://sql.example.com/health` prints `ok`.

To let in only your office or VPN, uncomment the `allow` and `deny` lines in the file.

## Update, go back, remove

Do these when nobody is in the middle of a change. Everyone has to log in again afterwards.

**Update with Docker**, in the `whoopsql` folder:

```sh
docker tag whoopsql:local whoopsql:previous
git pull
docker build -t whoopsql:local .
cd deploy
docker compose up -d
```

**Go back** to the version before, in `deploy/`:

```sh
docker tag whoopsql:previous whoopsql:local
docker compose up -d
```

**Without Docker:** keep the old file with `sudo cp /usr/local/bin/whoopsql /usr/local/bin/whoopsql.previous`, install the new one as above, then `sudo systemctl restart whoopsql`. To go back, copy `whoopsql.previous` over it and restart. Do not run two versions against the same database server at once.

**Remove with Docker**, in `deploy/`:

```sh
docker compose down -v
docker image rm whoopsql:local
sudo rm -r secrets .env
```

**Remove without Docker:**

```sh
sudo systemctl disable --now whoopsql
sudo rm -r /etc/systemd/system/whoopsql.service /etc/whoopsql /usr/local/bin/whoopsql
sudo systemctl daemon-reload
```

Also delete `/etc/nginx/conf.d/whoopsql.conf` if you added it. Your databases stay as they are. The last trace is on the database server, and **this deletes everything that could still be undone:**

```sql
DROP DATABASE _whoopsql;
DROP USER 'whoopsql'@'127.0.0.1';
```

## Undo data

Before a change that can be undone, WhoopSQL copies the old rows into a database called `_whoopsql` on **your own database server**. Nothing is sent anywhere else.

- It is kept for 7 days. Old copies are deleted when someone connects or makes a change, so if nobody opens WhoopSQL they stay longer.
- It takes disk space. Changing a million rows stores a million old rows. A dropped or emptied table keeps its full size until its copy is deleted.
- To free space earlier, delete a single backup from the history page.
- To see how much it uses:

```sql
SELECT ROUND(SUM(data_length + index_length) / 1024 / 1024) AS mb
FROM information_schema.tables WHERE table_schema = '_whoopsql';
```

- Everyone who can read `_whoopsql` can read those old rows, whichever database they came from. Personal data you delete also stays there until the copy goes.

**It is not a backup.** It lives on the same server and disk, covers only changes made through WhoopSQL, and not all of them. The page tells you before you run something that cannot be undone. Keep your normal backups.

## Settings

| Variable | Default | What it does |
|---|---|---|
| `WHOOPSQL_LISTEN` | `127.0.0.1:8306` (`0.0.0.0:8306` in the image) | Address and port to listen on |
| `WHOOPSQL_PASSWORD_FILE` | none | File with the page password |
| `WHOOPSQL_PASSWORD` | none | The same as plain text. Prefer the file. If both are set, the file wins |
| `WHOOPSQL_ALLOWED_HOSTS` | `localhost,127.0.0.1` | Names you can open the page under, separated by commas. No wildcards. Setting it replaces the default, `127.0.0.1` always stays |
| `WHOOPSQL_SECURE_COOKIE` | off | Set to `1` when the page is opened over HTTPS |
| `WHOOPSQL_DB_HOST` | none | Fills in the database server on the login page |
| `WHOOPSQL_DB_PORT` | none, `3306` when locked | Fills in the port |
| `WHOOPSQL_DB_USER` | none | Fills in the account name |
| `WHOOPSQL_DB_LOCK` | off | Set to `1` to allow only the server and port above. Needs `WHOOPSQL_DB_HOST` |
| `WHOOPSQL_DB_TLS` | `preferred` | Encryption to the database: `off`, `preferred`, `required` or `verify`. Once set, people can choose something stricter when they connect, but nothing looser. See [Database on another machine](#database-on-another-machine) |
| `WHOOPSQL_DB_TLS_CA` | none | Certificate file (PEM) to trust instead of the public ones. Only with `verify` |
| `WHOOPSQL_TRUSTED_PROXY` | none | Address of your own proxy, several separated by commas. Only requests from there may say who the visitor is, in `X-Forwarded-For`. Without it, all visitors behind a proxy share one limit for wrong passwords |

Without a page password, WhoopSQL prints a link that works once in its log. That suits your own computer. On a server, set a password.

The compose files also read `WHOOPSQL_IMAGE`, `WHOOPSQL_PORT` and `WHOOPSQL_DOMAIN` from `.env`. After changing `.env`, run `docker compose up -d`. On the command line there are `--listen`, `--port` and `--health`.

A login ends after 30 minutes without use.

## Database on another machine

By default WhoopSQL encrypts the connection when the database server offers it, and connects **without encryption when it does not**. On the same machine this does not matter. Over a network, choose one of these with `WHOOPSQL_DB_TLS`:

| Value | What happens | Safe against |
|---|---|---|
| `off` | Never encrypted | Nothing |
| `preferred` | Encrypted if the server offers it | Someone listening, but not someone who can change the traffic |
| `required` | No encryption, no connection. The certificate is not checked | Someone listening |
| `verify` | Encrypted, and the certificate must be trusted and match the server's name | Also someone pretending to be your database |

**For a database on another machine, use `verify`.** The address you connect to must be in the certificate. If your provider or your own server uses a private certificate authority, give WhoopSQL its file.

With Docker, put the file next to `compose.yaml` as `ca.pem`, add this to the `whoopsql` service:

```yaml
volumes:
  - ./ca.pem:/ca.pem:ro
```

and these lines to `.env`, with your own server:

```sh
WHOOPSQL_DB_HOST=db.example.com
WHOOPSQL_DB_TLS=verify
WHOOPSQL_DB_TLS_CA=/ca.pem
```

Without Docker, put the same three lines in `/etc/whoopsql/whoopsql.env`, with the real path of the file, for example `/etc/whoopsql/ca.pem`. The file is read at start, so restart after replacing it.

Do not open the database port to the whole internet, encrypted or not. Allow only the WhoopSQL server in the firewall.

## Just trying it

This starts WhoopSQL with its own empty MariaDB, away from your real databases. In `deploy/`:

```sh
openssl rand -hex 24 | sudo install -D -m 400 -o 65532 -g 65532 /dev/stdin secrets/whoopsql_password
openssl rand -hex 24 | sudo install -D -m 400 -o 999 -g 999 /dev/stdin secrets/db_root_password
echo 'WHOOPSQL_IMAGE=whoopsql:local' > .env
docker compose -f compose.with-db.yaml up -d
sudo cat secrets/whoopsql_password secrets/db_root_password
```

The first line printed is the page password, the second is the database password for `root`. Open the page as in way 1. To delete it together with its data: `docker compose -f compose.with-db.yaml down -v`.

## Coming from phpMyAdmin

- Both can run side by side on the same database. WhoopSQL adds only the `_whoopsql` database.
- There are two logins: the page password, then the database account you already know.
- `PMA_HOST` is `WHOOPSQL_DB_HOST` here, `PMA_PORT` is `WHOOPSQL_DB_PORT`. Leaving `PMA_ARBITRARY` off is `WHOOPSQL_DB_LOCK=1`.
- No PHP or web server is needed.
- Undo covers only changes made in WhoopSQL, not those made in phpMyAdmin or by your application.

## When something goes wrong

| You see | Why, and what to do |
|---|---|
| `invalid_host` | The name in the address bar is not in `WHOOPSQL_ALLOWED_HOSTS`. Add it. Behind nginx, check that `proxy_set_header Host $host;` is there |
| `host_locked` | Only the server and port in the settings are allowed. They must match exactly: `localhost` and `127.0.0.1` count as different |
| `1045 Access denied` | Wrong database password, or the account is not allowed from this address. The message shows the address the database saw, for example `'whoopsql'@'172.17.0.1'`. Use it, or `%`, as `__HOST__` in `grants.sql` |
| `no_privilege` | The database account lacks a permission that undo needs. Compare it with `grants.sql` |
| `Failed to read WHOOPSQL_PASSWORD_FILE: Permission denied` | In Docker the file must belong to user 65532: `sudo chown 65532:65532 secrets/whoopsql_password` |
| `tls_unavailable` | The database server offers no encryption, but `required` or `verify` asks for it. Turn on TLS on the database server |
| `tls_untrusted` | The certificate is not trusted, or it was made for another name or address. Check `WHOOPSQL_DB_TLS_CA` and the address you connect to |
| `tls_failed` | The two sides could not agree. Usually a database that knows only TLS 1.1 or older, or an old version 1 certificate (`UnsupportedCertVersion`). Renew the certificate or update the server. On the same machine you can choose `off` |
| `tls_locked` | You chose weaker encryption than `WHOOPSQL_DB_TLS` allows |
| Too many attempts | Wait a minute. If the whole team is blocked at once, `WHOOPSQL_TRUSTED_PROXY` is missing |
| Login works but the page asks again | `WHOOPSQL_SECURE_COOKIE=1` is set, but the page is open over `http://` |
| Connection refused from Docker | See below |

**Reaching a database on the server from Docker.** `compose.yaml` shares the server's network, so `127.0.0.1` is the server itself and nothing else is needed. If you start the container your own way, `127.0.0.1` is the container. Use `host.docker.internal` as the database server and, on Linux, add this to the service:

```yaml
extra_hosts:
  - "host.docker.internal:host-gateway"
```

The database must then also listen on Docker's network address, not only on `127.0.0.1` (`bind-address`), and the account must be allowed from there. Never open port 3306 to the internet for this.
