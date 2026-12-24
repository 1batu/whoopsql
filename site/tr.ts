import { fill } from './numbers';

// English is in index.html, so the page can be read without JavaScript. The keys are the data-t names there.
const text: Record<string, string> = {
  title: 'WHERE’i mi unuttunuz? Geri alın.',
  what: 'WhoopSQL, MySQL ve MariaDB için açık kaynak bir yönetim aracı. Silmeler, güncellemeler ve kaldırılan tablolar geri alınabilir. Geri alınamayacak bir işlem varsa bunu size baştan söyler.',
  run: 'Çalıştır',
  demoLink: 'Tam ekran deneme',
  installLink: 'Kurulum',

  how: 'Satırları değiştirmeden önce kopyalar.',
  how1: 'Silme ya da güncelleme çalıştırırsınız. WhoopSQL önce etkilenecek satırları kendi sunucunuzdaki <code>_whoopsql</code> veritabanına kopyalar.',
  how2: 'Geri al’a bastığınızda satırlar eski hâliyle yerine döner. Kaldırılan ya da boşaltılan tablo bütün olarak saklanır ve aynı şekilde geri gelir.',
  how3: 'O satırlardan birini bu arada başkası değiştirdiyse üstüne yazmaz. Hangi satırlar olduğunu gösterir, karar sizin.',
  how4: 'Kopyalar {kept} gün saklanır. Sunucunuzdan dışarı hiçbir şey gönderilmez.',
  server: 'Kendi veritabanı sunucunuz',
  deleted: 'Silinen satırlar',
  copied: 'Kopyaları',

  cannot: 'Geri alınamayacaksa önce söyler.',
  cannotText: 'Nedenini komut çalışmadan önce görürsünüz ve ayrıca onaylamanız gerekir. Şunlar geri alınamaz:',
  cannot1: 'Birincil anahtarı olmayan ya da tetikleyicisi olan tablolardaki değişiklikler',
  cannot2: 'Bağlı tablolardaki satırları da silen ya da değiştiren işlemler',
  cannot3: 'Başka tablolara bağlı bir tabloyu boşaltmak ya da kaldırmak',
  cannot4: 'SQL olarak yazdığınız INSERT, CREATE ve ALTER',
  cannot5: 'WhoopSQL dışında yapılan her değişiklik',
  cannot6: '{kept} günden eski değişiklikler',
  backup: 'Yedeğin yerini tutmaz. Kopyalar aynı sunucuda durur, her zamanki yedeklerinizi almaya devam edin.',

  edit: 'SQL’i yazılmadan önce görürsünüz.',
  editText: 'Hücreleri değiştirin, satır ekleyin, satır silin. Kaydedene kadar hiçbir şey gitmez, kaydedince hepsi tek işlemde yazılır. Aynı satırı bu arada başkası değiştirdiyse durur ve iki değeri de gösterir.',

  history: 'Kimin, neyi, ne zaman değiştirdiği bellidir.',
  historyText: 'WhoopSQL ile yapılan her değişiklik, onu yapan veritabanı hesabıyla birlikte geçmişe yazılır. Eski değerlere bakabilir, süresi dolmadıysa oradan geri alabilirsiniz. Değişiklik başkasınınsa önce sorar.',

  find: 'Sorgu yazmadan aradığınız satırı bulun.',
  findText: 'İstediğiniz sütuna göre süzün, sıralayın, bütün tabloda arayın. SQL’i gerekirse sorgu ekranında açın. Gördüğünüzü CSV, JSON ya da SQL olarak dışa aktarın.',

  install: 'Kendi sunucunuzda küçük bir program.',
  installText: 'Henüz hazır indirme yok, Docker ile bir kez kendiniz derliyorsunuz. Ortaya çıkan imaj sıkıştırılmış {image} MB (ARM). Boştayken yaklaşık {idle} MB, çalışırken yaklaşık {busy} MB bellek kullanıyor. MySQL {mysql} ve MariaDB {mariadb} ile denendi.',
  installNext: 'Sonra size uyan yolu seçin:',
  ssh: 'SSH üzerinden',
  sshText: 'Tek kişi için. İnternete hiçbir şey açılmaz.',
  domain: 'Alan adı ve HTTPS ile',
  domainText: 'Ekip için. Sertifikayı Caddy alır ve yeniler.',
  plain: 'Docker olmadan',
  plainText: 'Zaten nginx çalışan sunucular için. Tek dosya ve bir systemd servisi.',
  hosting: 'Paylaşımlı hosting’de çalışmaz. Kendi programınızı çalıştırabildiğiniz bir sunucu gerekir.',

  pma: 'phpMyAdmin kullanıyorsanız',
  pma1: 'phpMyAdmin yıllardır veritabanlarına bakıyor ve çok daha fazlasını yapıyor: dosya içe aktarır, hesapları yönetir, tablo tasarlar. Bunlar gerekiyorsa onu kullanmaya devam edin.',
  pma2: 'WhoopSQL günlük işler içindir: veriye bakmak, düzenlemek, SQL çalıştırmak ve gerekince geri dönmek. PHP istemez. İkisi aynı veritabanında yan yana çalışabilir.',

  mit: 'MIT lisanslı, ücretsiz ve açık kaynak.',
  source: 'Kaynak kod',
  license: 'Lisans',
  libraries: 'Kütüphane lisansları',
};

export const tr = Object.fromEntries(Object.entries(text).map(([key, value]) => [key, fill(value, 'tr')]));

/** What the pictures show, by their data-shot names. */
export const alts: Record<string, string> = {
  refuse: 'Sorgu ekranı bir müşteriyi silmeden önce uyarıyor: bu işlem geri alınamaz, çünkü başka tablolardaki satırları da değiştirir.',
  edit: 'Üç değişiklik kaydedilmeden önce, yazılacak SQL komutlarını gösteren pencere.',
  history: 'Geçmiş ekranı: değişiklikler, yapan hesaplar, geri alma süreleri ve seçili değişikliğin eski değerleri.',
  filter: 'İade edilen siparişlere göre süzülmüş ve tutara göre sıralanmış orders tablosu.',
};
