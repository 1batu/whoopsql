<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/media/logo-dark.svg">
    <img src="docs/media/logo-light.svg" alt="WhoopSQL" width="240">
  </picture>
</h1>

WhoopSQL, MySQL ve MariaDB için açık kaynak bir yönetim aracı. Silmeler, güncellemeler ve kaldırılan tablolar geri alınabilir. Geri alınamayacak bir işlem varsa bunu size baştan söyler.

<!-- Tanıtım sayfası yayınlanınca buraya ekleyin: Örnek veriyle, kurmadan [tarayıcınızda deneyin](https://1batu.github.io/whoopsql/). -->
[English](README.md)

![orders tablosundaki 48.200 satırın hepsi siliniyor, Geri al ile geri geliyor](docs/media/undo.gif)

## Neden

Er ya da geç birisi `WHERE` yazmadan `DELETE` çalıştırır. Bunun için dünkü yedeğe dönmek uzun sürer, üstelik o zamandan beri yapılan her şey kaybolur.

WhoopSQL satırları değiştirmeden önce eski hâllerini saklar. Böylece yalnız o değişikliği geri alırsınız, gerisine dokunulmaz.

## Hızlı başlangıç

Henüz yayınlanmış bir imaj yok, bir kez kendiniz derliyorsunuz. Git ve Docker gerekir.

```sh
git clone https://github.com/1batu/whoopsql.git
cd whoopsql
docker build -t whoopsql:local .
docker run --rm -p 127.0.0.1:8306:8306 whoopsql:local
```

Ekrana yazdığı bağlantıyı açın. Bağlantı bir kez çalışır. Sonra kendi veritabanı hesabınızla giriş yapın.

Veritabanı aynı bilgisayardaysa konteynerin içinden adresi `host.docker.internal` olur. Linux'ta son komuta `--add-host host.docker.internal:host-gateway` ekleyin. Veritabanının Docker ağından gelen bağlantıları da kabul etmesi gerekir.

Elinizde veritabanı yoksa [kurulum rehberi](docs/install/README.tr.md#yalnız-denemek-için) gerçek verinizden ayrı, boş bir tane açar.

## Geri alma nasıl çalışır

1. Silme ya da güncelleme çalıştırırsınız. WhoopSQL önce o satırları kendi sunucunuzdaki `_whoopsql` veritabanına kopyalar.
2. Geri al'a bastığınızda satırlar eski hâliyle yerine döner. Kaldırılan ya da boşaltılan tablo bütün olarak saklanır ve aynı şekilde geri gelir.
3. O satırlardan birini bu arada başkası değiştirdiyse üstüne yazmaz. Hangi satırlar olduğunu gösterir, karar sizin.

Kopyalar 7 gün saklanır ve veritabanı sunucunuzda yer kaplar.

### Neyi geri alamaz

- Birincil anahtarı olmayan ya da tetikleyicisi olan tablolardaki değişiklikler
- Bağlı tablolardaki satırları da silen ya da değiştiren işlemler
- Başka tablolara bağlı bir tabloyu boşaltmak ya da kaldırmak
- SQL olarak yazdığınız `INSERT`, `CREATE` ve `ALTER`
- WhoopSQL dışında yapılan her değişiklik
- 7 günden eski değişiklikler

Daha seyrek birkaç durum da var, örneğin `WHERE` içinde başka bir sorgu olması. Bir komut geri alınamayacaksa nedenini çalışmadan önce görürsünüz ve ayrıca onaylamanız gerekir.

**Yedeğin yerini tutmaz.** Kopyalar aynı sunucuda durur, her zamanki yedeklerinizi almaya devam edin.

## Başka ne yapar

**Tabloda düzenleme.** Hücreleri değiştirin, satır ekleyin, satır silin. Yazılacak SQL'i önce görürsünüz, hepsi tek işlemde yazılır.

![Üç değişiklik ve onlar için yazılacak SQL](docs/media/edit-tr-light.webp)

**Kim neyi değiştirdi.** WhoopSQL ile yapılan her değişiklik, onu yapan veritabanı hesabı ve eski değerlerle birlikte geçmişte durur.

![Geçmiş ekranı, sekiz ürünün değişmeden önceki fiyatlarıyla](docs/media/history-tr-light.webp)

**Sorgu yazmadan satır bulma.** İstediğiniz sütuna göre süzün, sıralayın, bütün tabloda arayın, sonucu CSV, JSON ya da SQL olarak dışa aktarın.

Türkçe ve İngilizce kullanılabilir, açık ve koyu teması var.

Dosya içe aktarmaz, hesap yönetmez, tablo tasarlamaz. Bunlar gerekiyorsa phpMyAdmin yapar, ikisi yan yana çalışabilir.

## Boyut

İmaj sıkıştırılmış yaklaşık 6 MB (ARM). Boştayken yaklaşık 1,5 MB, çalışırken yaklaşık 2 MB bellek kullanır. MySQL 8.4 ve MariaDB 12 ile denendi.

## Güvenlik

- Siz değiştirmedikçe yalnız kendi bilgisayarınızdan açılır.
- Sayfa parolası yoksa yalnız bir kez çalışan bir bağlantıyla açılır. Sunucuda parola belirleyin.
- Ardından herkes kendi veritabanı hesabıyla girer, ne yapabileceğini o hesap belirler. WhoopSQL veritabanı parolalarını saklamaz.
- Veritabanı bağlantısı şifrelenebilir, sertifikası da denetlenebilir.
- **Hesabı `_whoopsql`'i okuyabilen herkes oradaki eski satırları da okuyabilir**, hangi veritabanından gelmiş olurlarsa olsunlar.

## Sunucuya kurulum

[Kurulum rehberinde](docs/install/README.tr.md) üç yol var: tek kişi için SSH, ekip için alan adı ve HTTPS, bir de Docker'sız kurulum. Güncelleme, kaldırma ve bütün ayarlar da orada.

## Kaynaktan derleme

Node.js 22, güncel bir Rust, bir C derleyicisi ve CMake gerekir.

```sh
cd ui
npm ci
npm run build
cd ..
cargo build --release
./target/release/whoopsql
```

Yalnız arayüz üzerinde çalışacaksanız `ui` içinde `npm run dev` yeterli. Örnek veri kullanır, sunucu istemez.

## Katkı

Hata bulduysanız çalıştırdığınız komutu ve ne beklediğinizi yazıp bir issue açın. Büyük bir değişiklik için önce issue açın, üzerinde konuşalım. Testlerin nasıl çalıştırılacağı [tests/README.md](tests/README.md) dosyasında. Testler silinebilir, ayrı bir veritabanı sunucusu ister, kendi sunucunuzu kullanmayın.

## Lisans

[MIT](LICENSE)
