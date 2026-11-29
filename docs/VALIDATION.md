# Doğrulama ve ölçüm kayıtları

Bu belge, hangi kapıların çalıştırıldığını ve dalga raporlarında kaydedilen **gerçek** sonuçları aktarır. Amaç abartısız, tekrarlanabilir bir durum fotoğrafıdır. Kaynak: projenin yerel dalga raporları (`reports/wave-logs/dalga-06.md … dalga-13b.md`) ve kapı logları. Başka projelerin README veya commit mesajlarındaki FPS ve benzeri iddialar burada ölçüm olarak kullanılmaz.

## 1. Test koşulları

| Öğe | Değer |
|---|---|
| CPU | AMD Ryzen 9 9950X3D (16C / 32T) |
| GPU | GeForce RTX 4060 Ti 16 GB, sürücü `621.40` |
| RAM | 64 GB |
| OS | Windows 11 x64 |
| Profil | Series-S, 1920×1080 SDR |
| Çalıştırma | En az 120 sn; ana soak 361.8 sn; `draws/frame ≥ 500/1000` ile dünya penceresi |
| Telemetri | 5 sn'lik fps satırları; medyan FPS, %1 low, medyan ms, p99 ms; kümülatif yükleme sayacı |
| Gönderim | `victory-submit` fiziksel çekirdeğe sabitlenmiş (`VICTORY_SUBMIT_CORE`) |

**Uyarı:** "VRAM tepe (MB)" sütunlarındaki büyük değerler ("uploaded so far") **kümülatif yükleme sayacıdır**, anlık bellek doluluğu değildir. Anlık VRAM için güvenilir kayıtlar: temel profilde bütçe `15339 MB`, diag tepe `14920 MB`, release tepe `15280 MB`. Eşzamanlı VRAM/RAM tepe okuması yalnızca Dalga 12 soak'ta RAM working-set / commit olarak yapılmıştır.

Farklı günlerdeki oturumlar aynı sahne penceresinde tekrarlanmadığı için FPS serileri birbirinin devamı gibi yorumlanmamalıdır. 13A'nın `18.2 FPS` değeri 13B'de tekrarlanmamış, düzeltilmiş temel `13.0 FPS` olmuştur; bu bir iyileştirme iddiası değil, örneklem penceresi farkı olarak kaydedilmiştir.

## 2. Statik kapılar

Her dalga sonunda 10 kapı çalıştırılmış, **10/10 `EXITCODE=0`** kaydedilmiştir:

```text
cargo clippy --workspace --all-targets
cargo test -p victory-shader --lib
cargo test -p victory-gpu --lib
cargo test -p victory-hle --lib
VICTORY_HOST_WAVE=32 translate --validate
VICTORY_HOST_WAVE=64 translate --validate
VICTORY_HOST_WAVE=32 VICTORY_DXR=1 translate --validate
translate --linked <71 eşleşme> --validate
cargo build --release --locked        # diagnostics kapalı
cargo xtask policy
```

PowerShell'de ortam değişkeni şu şekilde ayarlanır:

```powershell
$env:VICTORY_HOST_WAVE = '32'
cargo run -p victory -- translate --validate
```

### Son ölçülen birim testi sayıları

| Dalga | shader | gpu | hle | policy | Clippy |
|---|---:|---:|---:|---|---|
| 6 | `349/0` (6 ignored) | `470/0` | `183/0` | 291 dosya, 0 | 71 uyarı (taban) |
| 8 | `349/0` | `472/0` | `183/0` | 291, 0 | 71 |
| 9 | `350/0` | `472/0` | `183/0` | 291, 0 | 71 |
| 10 | `350/0` | `472/0` | `183/0` | 291, 0 | 71 |
| 11S.2b | `353/0` | `474/0` | `183/0` | — | 71 |
| 12 | `353/0` | `474/0` | `183/0` | 291, 0 | 71 |
| 13A | `353/0` | `488/0` | `183/0` | 292, 0 | 70 |
| 13B | `353/0` | `492/0` | `183/0` | 292, 0 | 63 konum / 71 ham satır |

Dalga 13B'de `watch.rs` içindeki zamanlamaya duyarlı iki test paralel yük altında birer kez takıldı; tek tek ve üçüncü tam koşuda `492/0` elde edildi. İlgili dosyaya o turda dokunulmadığı için regresyon sayılmadı.

### Translate sayaçları (tüm turlarda korundu)

| Kapı | Sonuç |
|---|---|
| W32 program | `26177/26177`, kaynak `26177/26177` |
| W32 VS/PS | `14259/14259` |
| W32 CS | `2763/2763` |
| W64 CS | `2761/2763` — 2 × TGSM `32772 > 32768` (bilinen) |
| MS bağımsız | `8694/8765` — 71 aşırı boyutlu program |
| `translate --linked` | **71/71 çift 32768 bayt içinde ve geçerli**, `0 unmatched inputs` |
| DXR durumu | `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software` |

`8694/8765` bir eksiklik değil, ölçüm tanımıdır: o 71 program linked doğrulamayla geçerlidir. 13A ve 13B'de W32/W64/DXR sayaçlarında regresyon olmadı.

## 3. Canlı ölçümler (dalga dalga)

Aşağıdaki tablolar raporlardaki satırların aynen aktarımıdır. `%1 low` ve p99 değerleri yükleme spike'larından güçlü etkilenir.

| Oturum | Süre / oynanış | Medyan FPS | %1 low | Medyan ms | p99 ms | Kümülatif yükleme / VRAM sayacı | Hata |
|---|---|---:|---:|---:|---:|---|---|
| Dalga 6 | `211.9 sn` | `15.7` (oturmuş `~20.2`) | `0.2` | `65.3` | `6658.6` | `83558 MB` | 0 |
| Dalga 8 A (kapalı) | `211.8 sn` | `11.4` | `0.5` | `88.7` | `1914.2` | `77276 MB` | 0 |
| Dalga 8 B2 (`cap=2048`) | `211.8 sn` | `12.9` | `2.7` | `77.5` | `373.4` | `93058 MB` | 0 |
| Dalga 9 A (taban) | `211.3 sn` | `16.6` | `1.5` | `60.2` | `677.1` | `74229 MB` | 0 |
| Dalga 9 B (portlu) | `211.4 sn` | `14.8` | `1.6` | `67.8` | `644.1` | `90117 MB` | 0 |
| Dalga 10 SDR | `211.9 sn` | `11.3` | `1.4` | `88.9` | `731.8` | `79523 MB` | 0 |
| Dalga 10 DXR + `NO_SLAB` | `211.9 sn` | `19.4` | `5.6` | `53.1` | `178.4` | `85753 MB` | 0 |
| Dalga 10 varsayılan DXR | `57.2 sn` (erken) | — | — | — | — | — | `0x887A0006=1` |
| Dalga 11 | `211.8 sn` | `13.2` | `0.3` | `82.5` | `3801.9` | `76442 MB` | 0 |
| 11S.1 kapalı / açık | `~211 sn × 2` | `14.6 → 14.9` | — | `68.5 → 67.1` | — | — | 0 |
| 11S.2b A (taban) | `145.6 sn` | `21.0` | `0.4` | `48.1` | `2256.8` | VRAM `30031 MB` | 0 |
| 11S.2b B (sıcak) | `145.6 sn` | `20.9` | `4.8` | `47.8` | `209.4` | VRAM `43014 MB` | 0 |
| 11S.3 kapalı / açık | `~212 sn × 2` | `14.1 → 14.2` | — | `71.1 → 70.3` | — | — | 0 |
| 11S.4 kapalı / açık | `~212 sn × 4` | `11.4 / 11.8 → 19.4` | — | — | — | — | 0 |
| 11S.5 kapalı / açık | `~213 sn × 4` | `15.3 → 16.0` | — | `65.2 → 62.6` | `915.6` (açık) | — | 0 (SDR), DXR 3/3 hata |

11S.2b'nin soğuk-cache B koşusu (`20.4 FPS`, `p99 9771.3 ms`) eşzamanlı başka bir doğrulama süreci tarafından CPU yükü altında kaldığı için karşılaştırmaya dahil edilmedi; yalnızca stabilite kanıtı olarak kullanıldı.

### Dalga 12 — 300 sn soak

- Toplam `361.8 sn`, kesintisiz dünya/oynanış penceresi **312 sn**, 69 FPS örneği.
- Medyan **15.3 FPS**, %1 low `1.3`, medyan **65.5 ms**, p99 **745.8 ms**.
- RAM working-set tepe **32.64 GB**, private/commit tepe **41.46 GB**; eğri yükleme sonrası stabilize, sızma işareti yok.
- Kümülatif yükleme sayacı `107776 MB` (anlık VRAM değil).
- `0x887A0006 / DEVICE_REMOVED / panicked / first-chance / ERROR = 0`; `victory-submit` pinlemesi logda.
- 3 × 1920×1080 ekran görüntüsü elle incelendi: yüz/cilt, yaprak, su ve gökyüzü temiz; tek karelik titreme statik karelerle kesin kanıtlanamaz.

Çapraz profil kısa koşuları: `1440p` `70.8 sn / 30.0 FPS`, simüle 8 GB `70.7 sn / 29.7 FPS`, HDR `71.3 sn / 30.0 FPS` — çoğunlukla menü/ısınma penceresi, uzun oynanış ile karşılaştırılmaz. DXR `56.7 sn` sonlandı.

### Dalga 13A / 13B

13A ana koşuları (180 sn, 126–135 sn oynanış):

| Koşu | Medyan FPS | Medyan ms | p99 ms | Karar |
|---|---:|---:|---:|---|
| A (13A.4 opt-out) | `19.8` | `52.1` | `1291.6` | referans |
| A2 (tekrar, tüm portlar kapalı) | `18.2` | `55.2` | `392.2` | regresyon değil, pencere farkı |
| B (guard+journal+watch_apart) | `14.2` | `70.5` | `11339.3` | NO-GO |
| C (B + bury + land) | `13.3` | `75.7` | `477.0` | — |
| D (C + port_constants) | `12.7` | `81.2` | `430.3` | — |
| E (yalnız portlar) | `12.9` | `77.6` | `492.4` | düşüş library'den değil portlardan |
| F (yalnız `PORT_GUARD`) | `12.3` | `81.7` | `265.0` | NO-GO |
| G (yalnız `PORT_JOURNAL`) | `13.0` | `78.2` | `380.5` | NO-GO |
| H (yalnız `WATCH_APART`) | `1.0` | `1024.1` | `1390.1` | yıkıcı → temiz revert |
| I (13A.4 varsayılan) | `12.9` | `78.5` | `130.7` | p99 iyileşmesi, medyan maliyet |
| J (`KEEP_MB=0`) | `13.1` | `76.5` | `520.6` | p99 kompaksiyona duyarlı |

13B izolasyon koşuları (150 sn, 98–101 sn oynanış): hepsi kapalı `14.8 FPS / 69.0 ms / p99 340.6`; yalnız `BATCH` `14.9 / 67.5 / 276.3`; yalnız `STORE_LATER` `13.7 / 72.9 / 209.1`; yalnız boyuta göre `SAVE_S` `13.6 / 78.4 / 234.9`. Sonuç: `BATCH` açık kalır, `STORE_LATER` varsayılan kapalı, `SAVE_S` varsayılan `20 sn`.

13B canlı A/B (185 sn):

| Koşu | Medyan FPS | %1 low | Medyan ms | p99 ms | VRAM sayacı | RAM WS / commit |
|---|---:|---:|---:|---:|---:|---|
| 0 temel | `13.0` | `0.8` | `77.8` | `1316.0` | `78786 MB` | `27.54 / 37.52 GB` |
| 1 bury+land | `13.0` | `3.6` | `77.1` | `276.3` | `87307 MB` | `26.59 / 36.83 GB` |
| 2 13B.1+pressure | `12.9` | `3.8` | `77.4` | `266.0` | `79219 MB` | `26.85 / 36.46 GB` |
| 4 simüle 8 GB | `20.5` | `5.0` | `48.9` | `200.5` | `40573 MB` | `25.75 / 33.57 GB` |

Koşu 1'de medyan nötr, p99 `1316 → 276 ms` belirgin iyileşme, %1 low `0.8 → 3.6` kötüleşme: karışık sonuç, opt-in korundu. Koşu 4 farklı görev penceresinde ("Follow the plane") ölçüldüğü için `20.5 FPS` diğer satırlarla karşılaştırılmaz. Dört koşuda da hata sayacı `0/0/0/0/0`.

## 4. Yapılmayan ölçümler

Şu konular kanıt olmadığı için varsayılan değişikliğe dönüşmedi:

- Tam DXR anahtar matrisi (10 switch) koşulmadı; tek temiz koşular NO-GO kararını değiştirmedi.
- 8 GB VRAM ve AMD donanımında kapsamlı A/B yapılmadı.
- Eşzamanlı VRAM/tepe okuması ve motor içi `VICTORY_CAPTURE` temiz release build'inde kullanılamadı; ekran görüntüleri OS seviyesinde alındı.
- 13B.2/13B.3 ve kalan 13B.4 paketleri için kaynak uyumu/kanıt bulunamadı; spekülatif kod bırakılmadı.

Bu belge tek başına çalıştırılabilir bir test raporu değildir; ham logların yolları ilgili dalga raporlarında listelenmiştir.
