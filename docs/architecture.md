# Mimari

Bu belge, katmanların birbirini nasıl beslediğini ve kodun neden böyle bölündüğünü anlatır. Ölçüm sonuçları [VALIDATION.md](VALIDATION.md), anahtar kararları [SWITCHES.md](SWITCHES.md) içindedir.

## Veri akışı

```text
kullanıcı dosyaları (her zaman depo dışı)
   │
   ├─ başlık dosyaları ─► victory-pipeline ─► victory-game
   │                        victory-formats   victory-shader
   │                              │
   │                              ▼
   │                       cache_dir (dönüştürülmüş veri)
   │
   └─ çalıştırılabilir ──► victory-loader ──► başlık kodu (x86-64)
                            PE hazırlama, eşleme, TLS, bağlama
                                   │ import'lar
                                   ▼
                            victory-hle ──► host Windows API'leri
                                   │ D3D12.X
                                   ▼
                            victory-gpu ──► host D3D12
                                   │ pipeline oluşturma
                                   ▼
                            victory-shader ◄─► cache_dir
```

Shader'lar dosyalardan önceden dönüştürülmez: başlık bir pipeline oluşturduğunda, shader baytları nereden gelmiş olursa olsun (çalıştırılabilir, arşiv, bellek) o anda çevrilir. Ön ısınma yalnızca önbelleği doldurur; doğru davranışın garantisi değildir.

## Crate'ler

| Crate | Sorumluluk | Not |
|---|---|---|
| `victory-core` | yapılandırma, `ensure_outside_repo`, günlükleme | Tüm yazma yolları depo dışını zorunlu kılar |
| `victory-pe` | PE32+ ve import kütüphanesi okuma | Salt okunur; eşleme mantığı burada değil |
| `victory-loader` | eşleme, bağlama, TLS slotları, çökme raporu | `victory run --execute` modül+rva ve yığın adı verir |
| `victory-hle` | konsol API'leri, host geçiş politikası, sanal sürücü | Çevrimdışı servisler konsol davranışını taklit eder |
| `victory-gpu` | D3D12.X nesneleri, komut listeleri, bellek | Gözlem/kilit, gönderim ve kaynak yolları burada |
| `victory-shader` | konsol shader → host shader | SSA kurulumu, yapılandırma, kaynak izleme, DXIL emits |
| `victory-formats` | doku düzeni, detiling, BCPack, ses | BCPack sabit tabloları tek belgelenmiş istisnadır |
| `victory-pipeline` | dönüştürücü trait, içerik adresli önbellek | Önbellek anahtarı translator ayarlarına bağlıdır |
| `victory-game` | başlığa özel biçimler ve derleme kimlikleri | Platform kodu bundan bağımsız test edilir |
| `apps/victory` | `run`, `census`, `translate`, `replay` komutları | `census` çalıştırmadan sınıflandırmayı gösterir |
| `xtask` | asset policy ve git kancası | Allowlist denetimi pre-commit ile zorunlu |

## Import çözümü

Başlığın `dll!function` import'ları şu sırayla çözülür:

1. `victory-hle::modules` içindeki kendi uygulamamız (her zaman kazanır);
2. `HostPolicy` izin veriyorsa host'un kendi fonksiyonu;
3. Başlığın yanında bulunan ve aynı şekilde eşlenen bir DLL'in export'u;
4. Çağrıldığında adını söyleyen üretilmiş stub (`--unimplemented trap` hata ayıklayıcıya girer).

Konsola özel bir DLL'in `LoadLibrary*` çağrısı, uyguladığımız bir modül için sanal tanıtıcı döndürür; `GetProcAddress` kendi fonksiyonlarımızı bulur. Başlığa ait bir DLL için eşlenmiş görüntü döner. `QueryApiImpl`, sağlayıcı ve arayüz kimliğine göre çalışma zamanı nesnelerini verir; çevrimiçi alanlar çevrimdışı konsol gibi yanıt verir. Kalıcı kayıtlar `VICTORY_DATA_DIR` altındaki dosyalardır.

Başlık depolaması konsolda bir sürücüdür ve başlık yollarını buna göre kurar. `victory-hle::modules::files`, yol alan her import'u bağlar ve sanal sürücü yollarını host klasörüne çevirir. Statik TLS erişimleri slot 0 üzerinden çalışır; DLL olarak eşlenen görüntüler için ek slot kullanılır ve `victory-loader::tls` bu erişimleri yönlendirir.

## Shader hattı

1. `victory_shader::ir::build` yerel programı SSA'ya indirger; her makine talimatı bir SSA talimatıdır.
2. `victory_shader::structure` EXEC maskelerini kaldırır: wave maskesi testleri kare bazlı dallara, vektör talimatları yalnızca gereken yerlerde koruma alır.
3. `victory_shader::resource`, her descriptor ve skaler bellek adresini kök parametreye (tablo, heap, root descriptor, sabit) izler.
4. Waterfall döngülerinde ilk lane'den okunan descriptor'lar, maskeli seçim veya if/else yollarından her lane'in kendi yüküne izlenir ve tek geçişte non-uniform heap indeksiyle erişilir.
5. Üretilen DXIL, `translate --validate` ve (eşleşen programlar için) `translate --linked --validate` kapılarında doğrulanır.

`translate --validate` bağımsız çeviri yaptığından aşırı boyutlu mesh programları reddeder; sayı `8694/8765` olarak kalır. Bu programlar yalnızca eşleşen pixel shader ile bağlandığında geçerlidir ve ayrı kapıda `71/71` doğrulanır. Sayıyı değiştirmek için pixel bağlamı olmadan keyfi eşleştirme uydurmak gerekir; bu spekülatif olduğundan yapılmaz.

## Şifreleme ve önbellek

Dönüştürülmüş veri içerik adresli bir önbellekte tutulur; anahtar translator ayarlarının tam parmak izine bağlıdır. Bu yüzden shader davranışını değiştiren bir port soğuk önbellek yeniden derlemesi gerektirir ve ayrı ölçülür. Önbellek, ayarlar ve kayıtlar için varsayılan konum `%LOCALAPPDATA%\victory` olup `VICTORY_HOME` ile değiştirilebilir; tüm yollar `victory_core::ensure_outside_repo` denetiminden geçer.

## Test stratejisi

Platform kodu, başlık dosyaları olmadan test edilebilecek şekilde ayrılmıştır. `tests/fixtures/hle-probe` projeye ait stand-in bir "başlık"tır; yükleme ve HLE testleri bununla çalışır. Gerçek dosya gerektiren testler ortam değişkeninden yol alır ve ayarlanmadığında atlanır; anlık görüntü (snapshot) karşılaştırması yapılmaz, özellikler doğrulanır.
