# WhoopSQL'i kendi sunucunuza kurun

[English](README.md)

WhoopSQL tek ve küçük bir programdır. Bir web sayfası açar, oradan MySQL ya da MariaDB'nize kendi veritabanı hesabınızla girersiniz. Üç yoldan birini seçin:

| | Kimin için | İnternetten açılır mı |
|---|---|---|
| [1. SSH tüneli](#1-tek-kişi-ssh-ile) | Sunucusu olan tek kişi. **Emin değilseniz buradan başlayın.** | Hayır |
| [2. Alan adı ve HTTPS](#2-ekip-alan-adı-ve-https-ile) | Ekip ya da şirket | Evet, isterseniz yalnız ofisten ya da VPN'den |
| [3. Docker'sız](#3-dockersız-systemd-ve-nginx-ile) | Zaten nginx kullananlar | Evet, isterseniz yalnız ofisten ya da VPN'den |

**Paylaşımlı hosting'de ya da cPanel'de çalışmaz**, sağlayıcınız kendi programınızı sürekli çalıştırmanıza izin vermiyorsa. Root yetkiniz olan bir sunucu gerekir.

MySQL 8.4 ve MariaDB 12.0 ile denendi.

## Başlamadan önce

`git`, `openssl` ve Compose v2 içeren Docker kurulu bir Linux sunucu gerekir (`docker compose version` yanıt vermeli). 3. yolda Docker yalnız programı derlemek içindir, bu başka bir bilgisayarda da yapılabilir.

### WhoopSQL'i edinin

Henüz yayınlanmış bir imaj yok, bu yüzden bir kez derleyin:

```sh
git clone https://github.com/1batu/whoopsql.git
cd whoopsql
docker build -t whoopsql:local .
cd deploy
```

Derlemek, programı çalıştırmaktan çok daha ağırdır. Sunucunuz küçükse kendi bilgisayarınızda derleyip imajı gönderin. Bilgisayarınız ARM, sunucunuz değilse derlemeye `--platform linux/amd64` ekleyin.

```sh
docker save whoopsql:local | ssh kullanici@sunucu docker load
```

`ghcr.io/1batu/whoopsql` yayınlandığında derlemeyi atlayabilir, aşağıdaki `WHOOPSQL_IMAGE` satırını yazmayabilirsiniz.

### Veritabanı hesabı açın

Her gün root ile girmeyin. `deploy/` içindeyken aşağıdaki komut, tek veritabanını geri alma ile kullanabilen `whoopsql` adlı bir hesap açar. `shop` yerine kendi veritabanınızı yazın.

```sh
DB_PASS=$(openssl rand -hex 24)
sed "s/__DATABASE__/shop/; s/__HOST__/127.0.0.1/; s/__PASSWORD__/$DB_PASS/" grants.sql | sudo mysql
echo "$DB_PASS"
```

Yazılan parolayı parola yöneticinize kaydedin. WhoopSQL onu saklamaz, bağlanırken siz yazarsınız.

- Yeni MariaDB sürümlerinde komut `sudo mariadb` olur.
- Root'un parolası varsa önce `sudo mysql -p` ile girebildiğinizi görün, sonra satırın sonunu `| mysql -u root -p` yapın.
- Veritabanı Docker içindeyse `127.0.0.1` yerine `%` yazın. Önce `read -rs MYSQL_PWD; export MYSQL_PWD` ile parolayı girin, sonra `sudo mysql` yerine `docker exec -i -e MYSQL_PWD KAPSAYICI mysql -uroot` kullanın (MariaDB imajında `mariadb`). Portunu yalnız sunucunun kendisine açın: `127.0.0.1:3306:3306`.

[`grants.sql`](../../deploy/grants.sql) içinde birden çok veritabanı ve salt okunur hesap için de örnek var.

## 1. Tek kişi, SSH ile

WhoopSQL sunucunun kendi `127.0.0.1` adresini dinler. İnternete port açılmaz, şifrelemeyi SSH yapar.

Sunucuda, `deploy/` içinde:

```sh
openssl rand -hex 24 | sudo install -D -m 400 -o 65532 -g 65532 /dev/stdin secrets/whoopsql_password
echo 'WHOOPSQL_IMAGE=whoopsql:local' > .env
docker compose up -d
sudo cat secrets/whoopsql_password
```

Son satır WhoopSQL sayfasının parolasını yazar. Dosyanın sahibi 65532'dir, çünkü kapsayıcının içinde program bu kullanıcıyla çalışır.

**Doğrulama:** `docker compose ps` birkaç saniye sonra `healthy` gösterir.

Kendi bilgisayarınızda:

```sh
ssh -N -L 8306:127.0.0.1:8306 kullanici@sunucu
```

Bunu açık bırakın ve <http://localhost:8306> adresine gidin. Önce sayfa parolasını, sonra `whoopsql` veritabanı hesabını girin.

Veritabanınız başka portta ya da hesabın adı farklı mı? `.env` dosyasına `WHOOPSQL_DB_PORT=3307` ya da `WHOOPSQL_DB_USER=ad` ekleyip `docker compose up -d` komutunu yineleyin.

## 2. Ekip, alan adı ve HTTPS ile

1. yoldakilere ek olarak [Caddy](https://caddyserver.com) çalışır. Sertifikayı kendisi alır ve yeniler.

Sunucuyu gösteren bir alan adı gerekir. 80 ve 443 portları açık olmalı ve başka bir web sunucusu onları kullanmamalı. Zaten nginx kullanıyorsanız bunun yerine [site dosyasını](#nginx) kullanın.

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

`.env` içine kendi alan adınızı yazın. `COMPOSE_FILE` satırı, sonraki bütün `docker compose` komutlarının iki dosyayı birden kullanmasını sağlar.

**Doğrulama:** `curl https://sql.example.com/health` komutu `ok` yazar. Yazmıyorsa nedeni `docker compose logs caddy` söyler.

Sizi koruyanlar:

- **İki giriş.** Sayfa parolası ekipte ortaktır. Ardından herkes kendi veritabanı hesabıyla girer, ne yapabileceğini bu hesap belirler. Herkese ayrı hesap açın, geçmişte kimin ne yaptığı görünsün.
- **Tek veritabanı sunucusu.** `WHOOPSQL_DB_LOCK` açıktır, kimse sayfa üzerinden ağınızdaki başka makinelere ulaşamaz.
- **Yanlış parolalar.** Bir dakikada beş yanlış sayfa parolası, o ziyaretçiyi en çok bir dakika engeller.

**Daha iyisi: sayfayı bütün internete göstermeyin.** `Caddyfile` içindeki iki satırın başındaki `#` işaretini kaldırıp yalnız ofis ya da VPN adresinize izin verin, sonra `docker compose restart caddy` çalıştırın. Güvenlik duvarında 80 ve 443 açık kalsın, sertifika için gerekir.

Şirketinizde tek oturum açma (SSO) varsa WhoopSQL'in önüne bir giriş vekili koyabilirsiniz. WhoopSQL bunu bilmez, yine kendi parolasını sorar. Böyle bir ürünü denemedik.

**`_whoopsql` veritabanını okuyabilen herkes, WhoopSQL ile değiştirilen bütün veritabanlarının eski satırlarını görebilir.** Ayrıntı: [Geri alma verisi](#geri-alma-verisi).

## 3. Docker'sız, systemd ve nginx ile

Program, başka hiçbir şeye ihtiyaç duymayan tek dosyadır. Derlediğiniz imajdan çıkarın:

```sh
docker create --name whoopsql-copy whoopsql:local
docker cp whoopsql-copy:/whoopsql ./whoopsql
docker rm whoopsql-copy
```

Başka yerde derlediyseniz bu dosyayı ve `deploy` klasörünü sunucuya kopyalayın. Sunucuda, `deploy/` içinde:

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

**Doğrulama:** `systemctl status whoopsql` `active` gösterir, `curl http://127.0.0.1:8306/health` `ok` yazar.

Tek başınıza SSH ile mi kullanacaksınız? `whoopsql.env` dosyasının son üç satırını yazmayın ve burada durun. 1. yoldaki tünel aynen çalışır.

<a id="nginx"></a>
### nginx

[`nginx.conf`](../../deploy/nginx.conf) eksiksiz bir site dosyasıdır. İçine alan adınızı ve sertifika yollarınızı yazın. Her sertifika olur, örneğin certbot'un aldığı.

```sh
sudo cp nginx.conf /etc/nginx/conf.d/whoopsql.conf
sudo nginx -t && sudo systemctl reload nginx
```

**Doğrulama:** `curl https://sql.example.com/health` komutu `ok` yazar.

Yalnız ofise ya da VPN'e izin vermek için dosyadaki `allow` ve `deny` satırlarını açın.

## Güncelleme, geri dönme, kaldırma

Bunları kimse bir değişikliğin ortasında değilken yapın. Sonrasında herkes yeniden giriş yapar.

**Docker ile güncelleme**, `whoopsql` klasöründe:

```sh
docker tag whoopsql:local whoopsql:previous
git pull
docker build -t whoopsql:local .
cd deploy
docker compose up -d
```

Önceki sürüme **geri dönme**, `deploy/` içinde:

```sh
docker tag whoopsql:previous whoopsql:local
docker compose up -d
```

**Docker'sız:** eski dosyayı `sudo cp /usr/local/bin/whoopsql /usr/local/bin/whoopsql.previous` ile saklayın, yenisini yukarıdaki gibi kurun, sonra `sudo systemctl restart whoopsql` çalıştırın. Geri dönmek için `whoopsql.previous` dosyasını üzerine kopyalayıp yeniden başlatın. Aynı veritabanı sunucusunda iki sürümü birlikte çalıştırmayın.

**Docker ile kaldırma**, `deploy/` içinde:

```sh
docker compose down -v
docker image rm whoopsql:local
sudo rm -r secrets .env
```

**Docker'sız kaldırma:**

```sh
sudo systemctl disable --now whoopsql
sudo rm -r /etc/systemd/system/whoopsql.service /etc/whoopsql /usr/local/bin/whoopsql
sudo systemctl daemon-reload
```

Eklediyseniz `/etc/nginx/conf.d/whoopsql.conf` dosyasını da silin. Veritabanlarınız olduğu gibi kalır. Son iz veritabanı sunucusundadır ve **bu komut, hâlâ geri alınabilecek her şeyi siler:**

```sql
DROP DATABASE _whoopsql;
DROP USER 'whoopsql'@'127.0.0.1';
```

## Geri alma verisi

WhoopSQL, geri alınabilen bir değişiklikten önce eski satırları **kendi veritabanı sunucunuzdaki** `_whoopsql` veritabanına kopyalar. Başka hiçbir yere bir şey gönderilmez.

- 7 gün durur. Eskiyen kopyalar biri bağlandığında ya da değişiklik yaptığında silinir. Kimse WhoopSQL'i açmazsa daha uzun kalır.
- Disk kaplar. Bir milyon satırı değiştirmek bir milyon eski satır saklar. Silinen ya da boşaltılan tablo, kopyası silinene kadar tam boyutuyla durur.
- Daha erken yer açmak için geçmiş sayfasından tek tek yedek silebilirsiniz.
- Ne kadar yer kapladığını görmek için:

```sql
SELECT ROUND(SUM(data_length + index_length) / 1024 / 1024) AS mb
FROM information_schema.tables WHERE table_schema = '_whoopsql';
```

- `_whoopsql` veritabanını okuyabilen herkes, hangi veritabanından gelmiş olursa olsun bu eski satırları okuyabilir. Sildiğiniz kişisel veriler de kopya silinene kadar burada kalır.

**Yedek değildir.** Aynı sunucuda ve aynı disktedir, yalnız WhoopSQL ile yapılan değişiklikleri kapsar, onların da hepsini değil. Geri alınamayacak bir şeyi çalıştırmadan önce sayfa size söyler. Normal yedeklerinizi almaya devam edin.

## Ayarlar

| Değişken | Varsayılan | Ne yapar |
|---|---|---|
| `WHOOPSQL_LISTEN` | `127.0.0.1:8306` (imajda `0.0.0.0:8306`) | Dinlenen adres ve port |
| `WHOOPSQL_PASSWORD_FILE` | yok | Sayfa parolasının durduğu dosya |
| `WHOOPSQL_PASSWORD` | yok | Aynısı, düz metin olarak. Dosyayı yeğleyin. İkisi de varsa dosya geçerlidir |
| `WHOOPSQL_ALLOWED_HOSTS` | `localhost,127.0.0.1` | Sayfanın açılabileceği adlar, virgülle ayrılır. Yıldız olmaz. Yazınca varsayılanın yerine geçer, `127.0.0.1` hep kalır |
| `WHOOPSQL_SECURE_COOKIE` | kapalı | Sayfa HTTPS ile açılıyorsa `1` yapın |
| `WHOOPSQL_DB_HOST` | yok | Giriş sayfasındaki veritabanı sunucusunu doldurur |
| `WHOOPSQL_DB_PORT` | yok, kilitliyken `3306` | Portu doldurur |
| `WHOOPSQL_DB_USER` | yok | Hesap adını doldurur |
| `WHOOPSQL_DB_LOCK` | kapalı | `1` yapınca yalnız yukarıdaki sunucu ve porta izin verir. `WHOOPSQL_DB_HOST` ister |
| `WHOOPSQL_DB_TLS` | `preferred` | Veritabanına giden bağlantının şifrelenmesi: `off`, `preferred`, `required` ya da `verify`. Ayarlanınca kişiler bağlanırken daha sıkısını seçebilir, daha gevşeğini seçemez. Bkz. [Veritabanı başka makinedeyse](#veritabanı-başka-makinedeyse) |
| `WHOOPSQL_DB_TLS_CA` | yok | Herkesçe bilinenler yerine güvenilecek sertifika dosyası (PEM). Yalnız `verify` ile |
| `WHOOPSQL_TRUSTED_PROXY` | yok | Kendi vekil sunucunuzun adresi, birden çoksa virgülle. Ziyaretçinin kim olduğunu `X-Forwarded-For` ile yalnız oradan gelen istekler söyleyebilir. Yoksa vekil arkasındaki herkes yanlış parola sınırını ortak kullanır |

Sayfa parolası yoksa WhoopSQL, kaydına (log) bir kez kullanılabilen bir bağlantı yazar. Bu kendi bilgisayarınız için uygundur. Sunucuda parola koyun.

Compose dosyaları `.env` içinden `WHOOPSQL_IMAGE`, `WHOOPSQL_PORT` ve `WHOOPSQL_DOMAIN` değerlerini de okur. `.env` değişince `docker compose up -d` çalıştırın. Komut satırında `--listen`, `--port` ve `--health` vardır.

30 dakika kullanılmayan oturum kapanır.

## Veritabanı başka makinedeyse

WhoopSQL, veritabanı sunucusu destekliyorsa bağlantıyı kendiliğinden şifreler, **desteklemiyorsa şifresiz bağlanır**. İkisi aynı makinedeyse bunun önemi yoktur. Ağ üzerinden bağlanıyorsanız `WHOOPSQL_DB_TLS` ile birini seçin:

| Değer | Ne olur | Kime karşı korur |
|---|---|---|
| `off` | Hiç şifrelenmez | Kimseye |
| `preferred` | Sunucu destekliyorsa şifrelenir | Dinleyene, ama trafiği değiştirebilene değil |
| `required` | Şifreleme yoksa bağlanmaz. Sertifikaya bakmaz | Dinleyene |
| `verify` | Şifrelenir, sertifika güvenilir olmalı ve sunucunun adıyla tutmalı | Veritabanınızın yerine geçmeye çalışana da |

**Veritabanı başka makinedeyse `verify` kullanın.** Bağlandığınız adres sertifikada yazmalı. Sağlayıcınız ya da kendi sunucunuz özel bir sertifika otoritesi kullanıyorsa dosyasını WhoopSQL'e verin.

Docker ile: dosyayı `compose.yaml` yanına `ca.pem` adıyla koyun, `whoopsql` servisine şunu ekleyin:

```yaml
volumes:
  - ./ca.pem:/ca.pem:ro
```

`.env` dosyasına da kendi sunucunuzla şu satırları yazın:

```sh
WHOOPSQL_DB_HOST=db.example.com
WHOOPSQL_DB_TLS=verify
WHOOPSQL_DB_TLS_CA=/ca.pem
```

Docker'sız kurulumda aynı üç satırı `/etc/whoopsql/whoopsql.env` dosyasına, dosyanın gerçek yoluyla yazın, örneğin `/etc/whoopsql/ca.pem`. Dosya açılışta okunur, değiştirince yeniden başlatın.

Şifreli olsun olmasın, veritabanı portunu bütün internete açmayın. Güvenlik duvarında yalnız WhoopSQL sunucusuna izin verin.

## Yalnız denemek için

Bu, WhoopSQL'i kendi boş MariaDB'siyle, gerçek veritabanlarınızdan ayrı başlatır. `deploy/` içinde:

```sh
openssl rand -hex 24 | sudo install -D -m 400 -o 65532 -g 65532 /dev/stdin secrets/whoopsql_password
openssl rand -hex 24 | sudo install -D -m 400 -o 999 -g 999 /dev/stdin secrets/db_root_password
echo 'WHOOPSQL_IMAGE=whoopsql:local' > .env
docker compose -f compose.with-db.yaml up -d
sudo cat secrets/whoopsql_password secrets/db_root_password
```

Yazılan ilk satır sayfa parolası, ikincisi `root` veritabanı hesabının parolasıdır. Sayfayı 1. yoldaki gibi açın. Verisiyle birlikte silmek için: `docker compose -f compose.with-db.yaml down -v`.

## phpMyAdmin'den geçenler için

- İkisi aynı veritabanında yan yana çalışabilir. WhoopSQL yalnız `_whoopsql` veritabanını ekler.
- İki giriş vardır: sayfa parolası, sonra zaten bildiğiniz veritabanı hesabı.
- `PMA_HOST` burada `WHOOPSQL_DB_HOST`, `PMA_PORT` ise `WHOOPSQL_DB_PORT` olur. `PMA_ARBITRARY` kapalıyken olan davranış `WHOOPSQL_DB_LOCK=1` ile aynıdır.
- PHP ya da web sunucusu gerekmez.
- Geri alma yalnız WhoopSQL'de yapılan değişiklikleri kapsar, phpMyAdmin'de ya da uygulamanızda yapılanları değil.

## Bir şey ters giderse

| Gördüğünüz | Nedeni ve çözümü |
|---|---|
| `invalid_host` | Adres çubuğundaki ad `WHOOPSQL_ALLOWED_HOSTS` içinde yok. Ekleyin. nginx arkasındaysa `proxy_set_header Host $host;` satırının durduğuna bakın |
| `host_locked` | Yalnız ayarlardaki sunucu ve porta izin var. Birebir aynı olmalı: `localhost` ile `127.0.0.1` farklı sayılır |
| `1045 Access denied` | Veritabanı parolası yanlış ya da hesabın bu adresten girme izni yok. İleti veritabanının gördüğü adresi yazar, örneğin `'whoopsql'@'172.17.0.1'`. `grants.sql` içindeki `__HOST__` yerine onu ya da `%` yazın |
| `no_privilege` | Veritabanı hesabında geri almanın istediği bir yetki eksik. `grants.sql` ile karşılaştırın |
| `Failed to read WHOOPSQL_PASSWORD_FILE: Permission denied` | Docker'da dosyanın sahibi 65532 olmalı: `sudo chown 65532:65532 secrets/whoopsql_password` |
| `tls_unavailable` | Veritabanı sunucusu şifreleme sunmuyor, ama `required` ya da `verify` istiyor. Veritabanı sunucusunda TLS'i açın |
| `tls_untrusted` | Sertifikaya güvenilmiyor ya da başka bir ad veya adres için verilmiş. `WHOOPSQL_DB_TLS_CA` ayarına ve bağlandığınız adrese bakın |
| `tls_failed` | İki taraf anlaşamadı. Çoğunlukla yalnız TLS 1.1 ya da daha eskisini bilen bir veritabanı veya eski, sürüm 1 bir sertifikadır (`UnsupportedCertVersion`). Sertifikayı yenileyin ya da sunucuyu güncelleyin. Aynı makinedeyse `off` seçebilirsiniz |
| `tls_locked` | `WHOOPSQL_DB_TLS` ayarının izin verdiğinden daha zayıf bir şifreleme seçtiniz |
| Çok fazla deneme | Bir dakika bekleyin. Bütün ekip aynı anda engelleniyorsa `WHOOPSQL_TRUSTED_PROXY` eksiktir |
| Giriş oluyor ama sayfa yeniden parola soruyor | `WHOOPSQL_SECURE_COOKIE=1` açık, ama sayfa `http://` ile açılmış |
| Docker'dan bağlantı reddedildi | Aşağıya bakın |

**Docker'dan sunucudaki veritabanına ulaşmak.** `compose.yaml` sunucunun ağını paylaşır, bu yüzden `127.0.0.1` sunucunun kendisidir ve başka bir şey gerekmez. Kapsayıcıyı kendi yönteminizle başlatırsanız `127.0.0.1` kapsayıcının kendisi olur. Veritabanı sunucusu olarak `host.docker.internal` yazın, Linux'ta ayrıca servise şunu ekleyin:

```yaml
extra_hosts:
  - "host.docker.internal:host-gateway"
```

Bu durumda veritabanı yalnız `127.0.0.1` değil, Docker'ın ağ adresini de dinlemeli (`bind-address`) ve hesabın oradan girme izni olmalı. Bunun için 3306 portunu asla internete açmayın.
