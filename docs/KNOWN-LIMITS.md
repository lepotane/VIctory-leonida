# Bilinen sınırlar ve NO-GO kararları

Bu belge, ölçülmüş veya kaydedilmiş eksiklikleri abartmadan listeler. "NO-GO", ilgili özelliğin varsayılan olarak açılmadığı ve mevcut kanıtla açılmasının güvenli olmadığı anlamına gelir. Kaynak: dalga raporları ve kapı logları.

## 1. Varsayılan DXR — NO-GO

| Oturum | Sonuç |
|---|---|
| Dalga 10, `VICTORY_DXR=1` | `57.2 sn` içinde `host GPU device removed`, `0x887A0006=1`, `ERROR=1` → ≥120 sn kapısı geçilemedi |
| Dalga 10, `DXR + NO_SLAB` | `211.9 sn` kesintisiz, `19.4 FPS / 53.1 ms`, `p99 178.4 ms`, hata 0 |
| Dalga 11S.5, `LAND_ASIDE + NO_SLAB` | `59.3 sn` içinde aynı hata; üç koşuda da ~`57 sn` imzası tekrarlandı |
| Dalga 12, `DXR + NO_SLAB` | `56.7 sn` içinde `0x887A0006=1`, breadcrumb `0x887A0004` |
| Dalga 11S.2b / 11S.3 / 11S.4 | Portlu ve portlu olmayan ikililer aynı hata sınıfını verdi → hata portlara atfedilemez |

`NO_SLAB` bazı oturumlarda uzun koşuyu stabilize etti; 11S.5'te bunun tekrarlanmaması hatanın senaryo/slab yaşam döngüsüne bağlı olduğunu gösterir. Kök neden kesinleşmeden ve tam anahtar matrisi koşulmadan varsayılan DXR açılmayacak. `NO_SLAB` da varsayılan değildir.

## 2. Shader doğrulama sayaçları

- Bağımsız `translate --validate` çıktısı **MS `8694/8765`** olarak kalır. 71 aşırı boyutlu mesh shader tek başına 32768 bayt sınırını aşar.
- Bu 71 program `translate --linked <eşleşen pixel shader> --validate` ile **71/71** geçerlidir (`0 unmatched inputs`, 28672/21504/20480 bayt).
- W64 CS `2761/2763`: 2 programda TGSM `32772 > 32768`. Bu bilinen açıktır, regresyon değildir.
- Sayaçları keyfi eşleştirmeyle `8765/8765` yapmak spekülatif olacağından yapılmamıştır.

## 3. Görsel ve sahne eksiklikleri

- **Koyu / az aydınlatmalı sahneler:** Gece sürüşü, loş iç mekânlar ve karanlık koridorlar gölgeleri ezebilir; yüz ve geometri siluetleri kaybolabilir. `VICTORY_AMBIENT_FLOOR=0.42`, `VICTORY_SHADOW_LIFT=0.20` ve ortam geçişleri kısmi hafifletme sağlar; tonemapping/oto-pozlama eğrisi ve luminance-aware SSAO tabanı hâlâ açık araştırma konusudur.
- **Uzak titreme ve doku akışı:** Hızlı kamera hareketlerinde uzun mesafeli yaprak/yapı titremesi ve kısa doku gelme gecikmesi görülebilir.
- **Görsel kanıtın sınırı:** Dalga 12'de üç 1920×1080 ekran görüntüsü elle incelendi; tek karelik flicker statik karelerle kesin kanıtlanamaz. Motor içi `VICTORY_CAPTURE` yalnızca `diagnostics` feature ile çalışır, temiz release build'inde kullanılamadı.

## 4. Performans ve bellek

- **Yükleme spike'ları:** p99 frame time yükleme anlarına duyarlıdır. Dalga 12 soak `745.8 ms`, 13B temel koşusu `1316.0 ms`, Dalga 6 `6658.6 ms` kaydedildi. Medyan FPS bunlardan etkilenmez, ancak akıcılık algısını bozar.
- **Sahne penceresi farkı:** 13A `18.2 FPS` değeri 13B'de tekrarlanmadı (`13.0 FPS` düzeltilmiş temel). Fark sahne/önbellek/termal penceresine atfedildi; iyileştirme iddiası yok.
- **VRAM ölçümü:** Büyük MB değerleri kümülatif yükleme sayacıdır, anlık doluluk değildir. Anlık tepe için güvenilir kayıt: `15280 MB` / `15339 MB` bütçe (16 GB kart). Doku üst sınırının VRAM tasarrufu doğrudan kanıtlanamadı.
- **RAM:** 64 GB sistem RAM'i önerilir. Dalga 12'de working-set `32.64 GB`, commit `41.46 GB` tepe; sızma işareti yok.
- **CPU sınırı:** Gönderim hazırlama ve kopyalar çoğu oturumda darboğazdır; `victory-submit` fiziksel çekirdek pinlemesi korunur, yeni helper thread'ler varsayılan olarak eklenmez.

## 5. Donanım kapsamı

- 8 GB VRAM ve AMD tarafı bu oturumda kapsamlı A/B ile doğrulanmadı. `VICTORY_TEXTURE_MAX_SIZE`, `VICTORY_PORT_CONSTANTS`, `VICTORY_LIBRARY_*` ve diğer bellek anahtarları bu yüzden varsayılan kapalı veya mevcut değerinde.
- Wave64 `CS 2761/2763` açığı 32-lane decal collector ile ilgilidir; ilgili port iki kez revert edilmiştir.
- Farklı GPU'larda (ör. RTX 20/30 serisi, RDNA) AH/DLSS/FSR yolları bu SDR test ortamında etkin olmadığı için ölçülememiştir; eksiklik "lisans" veya "ilgi yok" gerekçesiyle değil, kanıt eksikliğiyle kaydedilmiştir.

## 6. Kararlılık ve araç zinciri

- İlk açılışta çerçeve üretimi bazen D3D12 başlatılmadan önce erken çıkabilir; yeniden çalıştırmak normalde sorunsuzdur.
- `clippy --workspace --all-targets` çıkış kodu 0 olsa da **71 taban uyarı** vardır (dead-code, `dropping_copy_types`, `manual_is_multiple_of`). Yeni uyarı eklenmemiştir; ayrı bir temizlik turu gerekir.
- `watch.rs` içindeki iki zamanlamaya duyarlı test yük altında geçici olarak takılabilir; 13B'de üçüncü tam koşuda `492/0` alındı ve ilgili dosyaya o turda dokunulmadı.
- PowerShell 5.1'de büyük/küçük harfe duyarsız `-match`, `VICTORY_*` içindeki `I` harfini yakalayamadığı için Dalga 13A'nın ilk dört koşusunda anahtarlar uygulanmamıştı; harness `-cmatch` ile düzeltildi ve koşular baştan yapıldı. Benzer tuzak `w6-live-test.ps1` içinde de mevcuttur.
- `Select-String -InputObject` dizi üzerinde satır saymadığı için eski harness'te `ERROR=0` yanıltıcı olabiliyordu; yeni harness satır bazlı sayım kullanır.

## 7. Kapsam dışı

- Bu depoda başlatıcı, indirilebilir paket, yürütülebilir dosya veya telifli varlık yoktur. Kullanıcı kendi dosyalarını ve çalışma ortamını kendisi sağlar.
- Yalnızca kaynak kod ve dokümantasyondur; yayın etiketi bir kaynak anlık görüntüsüdür, ikili dağıtımı değildir.
