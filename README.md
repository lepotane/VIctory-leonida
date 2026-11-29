# VIctory-leonida

`GPL-3.0-or-later` · `Rust 2024` · `Windows 11 x64` · `D3D12` · `DXIL` · `clean-room` · `ikili içermez`

**Windows üzerinde, kullanıcının kendi yasal konsol derlemesinden çalışan; PE yükleme, HLE çalışma zamanı, D3D12 çevirisi ve DXIL shader dönüşümünü tek bir süreçte birleştiren açık kaynaklı bir uyumluluk katmanı.**

> **Yasal uyarı — [LEGAL.md](LEGAL.md):** Bu depo yalnızca kaynak kod ve dokümantasyondur. İçinde hedef başlığa ait hiçbir dosya, yürütülebilir, anahtar, doku, shader, ekran görüntüsü veya ikili döküm yoktur. `.gitignore` ve `cargo xtask policy` bunu zorunlu kılar ([docs/asset-policy.md](docs/asset-policy.md)). Derlemeyi kullanmak için gereken dosyaları kullanıcı kendisi temin eder ve depo dışında tutar. Hayran yapımı, resmî olmayan, bağımsız bir araştırma projesidir; konsol üreticisi veya başlık sahibiyle ilişkisi yoktur.

---

## Ne yapar?

Konsol için derlenmiş bir çalıştırılabilir dosyayı Windows'ta yerel x86-64 kodu olarak çalıştırır. Çalışma zamanı, başlığın kullandığı konsol sistem çağrılarını kendi uygulamalarıyla karşılar; grafik komutlarını ve shader'ları host D3D12'ye çevirir; sıkıştırılmış doku/ses biçimlerini çözer; tüm türetilmiş veriyi depo dışındaki önbelleğe yazar.

| Özellik | Açıklama |
|---|---|
| **Sıfır varlık** | Depoda telifli dosya yok; her şey kullanıcının kendi dosyalarından üretilir |
| **Katmanlı mimari** | Platform kodu başlığa özel koddan ayrılmıştır; çoğu crate herhangi bir konsol başlığıyla test edilebilir |
| **Güvenli varsayılanlar** | Deneysel iyileştirmeler opt-in'dir; donanım sınıfı kanıtlanmadan varsayılan açılmaz |
| **Doğrulanabilir kapılar** | Derleme, birim testleri, translate sayaçları, asset policy ve uzun canlı koşular tek raporda |
| **Tek dosya çalıştırma** | `victory` komut satırı; harici bir başlatıcı veya kurulum gerekmez |

---

## Mimari

```text
kullanıcı dosyaları (depo dışı)        uyumluluk katmanı
────────────────────────────           ──────────────────────────────────────────
başlık dosyaları ────────────────────► victory-pipeline + victory-game
                                       (victory-formats, victory-shader)
                                                  │
                                                  ▼
                                       cache_dir: dönüştürülmüş veri
                                                  │
başlık çalıştırılabilir ─► victory-loader ──► başlık kodu (yerel x86-64)
                          hazırla, eşle, bağla     │ import'lar
                                                  ▼
                                       victory-hle ── host Windows API'leri
                                                  │ D3D12.X
                                                  ▼
                                       victory-gpu ──► host D3D12
                                                  │ pipeline oluşturma anında shader
                                                  ▼
                                       victory-shader ◄─► cache_dir
```

| Crate | Görev |
|---|---|
| `victory-core` | yapılandırma, depo-dışı yol garantisi, günlükleme |
| `victory-pe` | salt-okunur PE32+ ve import kütüphanesi analizi |
| `victory-loader` | görüntüyü hazırlama, eşleme, bağlama ve çalıştırma; TLS, çökme raporu |
| `victory-hle` | konsol API uygulamaları, host geçiş politikası, dosya sanal sürücüsü |
| `victory-gpu` | D3D12.X nesneleri, komut listeleri ve GPU belleği → host D3D12 |
| `victory-shader` | konsol shader kapları → host shader; yapılandırma ve doğrulama |
| `victory-formats` | doku yerleşimleri, detiling, BCPack, ses codec'leri |
| `victory-pipeline` | dönüştürücü arayüzü, içerik adresli önbellek |
| `victory-game` | başlığa özel biçimler, derleme kimlikleri, kancalar |
| `apps/victory` | komut satırı ön yüz (`run`, `census`, `translate`, `replay`, …) |
| `xtask` | asset policy denetimi, git kancası kurulumu |

Detaylı akış için [docs/architecture.md](docs/architecture.md).

---

## Kurulum ve derleme

### Ön koşullar

- Windows 10/11 x64, AVX2 işlemci, Shader Model 6.6 ve mesh shader destekli D3D12 GPU
- Rust araç zinciri (`rust-toolchain.toml` sabitler) + MSVC C++ Build Tools ve Windows SDK
- 64 GB sistem RAM'i önerilir; 16 GB VRAM sınıfı bir kart test edilen profildir

### Derleme

```powershell
git clone https://github.com/lepotane/VIctory-leonida.git
cd VIctory-leonida
cargo build --release --locked -p victory
cargo xtask install-hooks        # pre-commit: cargo xtask policy --staged
```

İlk derleme uzun sürer; çoğu zaman CPU ve shader dönüşümüyle ilgilidir. `cargo xtask policy` depo içindeki dosyaları allowlist'e göre denetler; son ölçümde **293 dosya, 0 ihlal**.

### Yapılandırma ve çalıştırma

```powershell
copy victory.example.toml victory.toml   # git tarafından yok sayılır
# victory.toml içinde game_dir değerini kendi dosyalarının olduğu depo-dışı klasöre ayarla
$env:VICTORY_GAME_DIR = 'D:\kendi-dosyalarim\derleme'
.\scripts\windows\play-rtx-1080p.ps1
```

`victory.toml` ve ortam değişkenleri yalnızca sana ait yolları tutar; hiçbiri depoya girmez. Tüm türetilmiş veri `cache_dir` altında, depo dışında birikir. Yardımcı betikler (`scripts/windows/`) profil seçimi, ısınma ve çerçeve üretimi ayarları içindir; indirilebilir bir paket veya başlatıcı bu depoda yoktur.

---

## Doğrulama kapıları

Her değişiklik aşağıdaki kapılardan geçer; sayılar kayıtlı dalga raporlarındaki **gerçek** çıktılardır:

```powershell
cargo clippy --workspace --all-targets
cargo test -p victory-shader --lib
cargo test -p victory-gpu --lib
cargo test -p victory-hle --lib
$env:VICTORY_HOST_WAVE = '32'; cargo run -p victory -- translate --validate
$env:VICTORY_HOST_WAVE = '64'; cargo run -p victory -- translate --validate
cargo build --release --locked
cargo xtask policy
```

| Kapı | Son ölçülen durum |
|---|---|
| `translate --validate` (W32) | program `26177/26177`, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| `translate --validate` (W64) | CS `2761/2763` (bilinen 2 TGSM sınırı), MS `8694/8765` |
| `translate --linked` | aşırı boyutlu **71/71** mesh programı,eşleşen pixel shader ile 32768 bayt içinde geçerli |
| DXR durumu | `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software`; varsayılan açık değil |
| Birim testleri (son tur) | shader `353/0`, gpu `492/0`, hle `183/0` |
| Asset policy | `293 files ok`, `policy=0` |
| Canlı kapı | 10/10 kapı `EXITCODE=0` |

> **Ölçüm tanımı:** bağımsız `translate --validate` sayacı tasarım gereği `8694/8765` kalır; 71 program yalnızca pixel shader ile bağlandığında doğrulanır. Sayacı keyfi eşleştirmeyle değiştirmek spekülatif olacağından yapılmamıştır. Ayrıntı: [docs/VALIDATION.md](docs/VALIDATION.md).

---

## Opt-in anahtar felsefesi

Yeni bir optimizasyon yalnızca aynı donanımda, aynı sahne penceresinde, alternatif A/B koşularıyla medyan ve p99 değerlerini iyileştirdiğinde varsayılana alınır. Medyan kanıtı olmayan, yalnızca p99'u iyileştiren veya farklı donanımda doğrulanmamış her değişiklik `VICTORY_*` anahtarıyla opt-in kalır. Donanım sınıfı tespit edilemediğinde güvenli yol seçilir; 8 GB VRAM ve AMD tarafı bu oturumda ölçülmediği için varsayılan davranış değiştirilmemiştir.

Örnekler: `VICTORY_TEXTURE_MAX_SIZE`, `VICTORY_BVH_INPUT_SKIP`, `VICTORY_ASK_RESERVATION`, `VICTORY_BURY_ASIDE`, `VICTORY_LAND_ASIDE`, `VICTORY_PORT_GUARD`, `VICTORY_PORT_JOURNAL`, `VICTORY_TEXTURE_ROOM_EXACT`, `VICTORY_ARENA_LINE`, `VICTORY_ARENA_BUDGET`, `VICTORY_PRESSURE_CARD_PERCENT`, `VICTORY_READBACK_POOL`, `VICTORY_DXR` (varsayılan kapalı).

Tam liste, varsayılanlar ve karar gerekçeleri: [docs/SWITCHES.md](docs/SWITCHES.md).

---

## Performans: ölçüm yöntemi ve gerçek sonuçlar

**Test makinesi:** Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB (sürücü `621.40`) + 64 GB RAM, Windows 11 x64. **Profil:** Series-S, 1920×1080 SDR, `victory-submit` fiziksel çekirdeğe sabitlenmiş. Her koşu aynı girişlerle, en az 120 sn (soak testinde 300+ sn) yapılır; `draws/frame` eşiğiyle dünya sahnesi pencereleri ayrılır. Medyan FPS ve frame time, yüzdelik p99 ve kümülatif sayaçlar aynı oturumda raporlanır.

Farklı günlerdeki oturumlar farklı sahne/önbellek/termal pencerelerinde yapıldı; bu yüzden aşağıdaki satırlar **birikimli kazanç değil**, ayrı ayrı ölçülmüş oturumlardır.

| Oturum | Süre / oynanış | Medyan FPS | Medyan ms | p99 ms | Not |
|---|---|---:|---:|---:|---|
| Temel 1080p profili (`v0.1.0`) | 8/15 örnek | `16.5 → 19.4` | `65.1 → 58.4` | — | Aynı oturumda öncesi/sonrası; GPU `9.1 → 6.4 ms` |
| Dalga 6 | `211.9 sn` | `15.7` (oturmuş pencere `~20.2`) | `65.3` | `6658.6` | p99 tek yükleme spike'ı |
| Dalga 8 (doku üst sınırı, opt-in) | `211.8 sn` | `11.4 → 12.9` | `88.7 → 77.5` | `1914.2 → 373.4` | VRAM tasarrufu doğrudan ölçülemedi |
| Dalga 9 (translator doğruluğu) | `211.3 / 211.4 sn` | `16.6 → 14.8` | `60.2 → 67.8` | `677.1 → 644.1` | Sıcak önbellek + sahne kayması; sistematik regresyon yok |
| Dalga 10 (SDR / DXR+`NO_SLAB`) | `211.9 sn` | `11.3` / `19.4` | `88.9` / `53.1` | `731.8` / `178.4` | Varsayılan DXR 57.2 sn'de aygıt hatası → **NO-GO** |
| Dalga 11S.2b (71 eşleşme) | `145.6 sn × 2` | `21.0 → 20.9` | `48.1 → 47.8` | `2256.8 → 209.4` | Fark gürültü seviyesinde; p99 yükleme anına bağlı |
| Dalga 11S.4 (`BURY_ASIDE`, opt-in) | `~212 sn × 4` | `11.4 / 11.8 → 19.4` | — | — | Tutucu kazanım; tam DXR matrisi yapılmadı |
| Dalga 11S.5 (`LAND_ASIDE`, opt-in) | `~213 sn × 4` | `15.3 → 16.0` | `65.2 → 62.6` | `915.6` (açık) | Gürültü seviyesinde; varsayılan açılmadı |
| **Dalga 12 (ana soak)** | `361.8 sn` / **312 sn oynanış** | **`15.3`** | **`65.5`** | **`745.8`** | RAM WS tepe `32.64 GB`, commit `41.46 GB`; 0 hata |
| Dalga 13A (temel tekrar A2) | `180 sn` | `18.2` | `55.2` | `392.2` | Library ile p99 `130.7 ms`; medyan maliyet var |
| Dalga 13B (düzeltilmiş temel) | `186.3 sn` / `128 sn` | `13.0` | `77.8` | `1316.0` | `BURY_ASIDE`+`LAND_ASIDE` ile p99 `276.3 ms` |
| Dalga 13B (simüle 8 GB) | `121.3 sn` / `72 sn` | `20.5` | `48.9` | `200.5` | **Farklı görev penceresi**, diğer satırlarla karşılaştırılmaz |

> **VRAM notu:** raporlardaki `78,786 MB`, `107,776 MB` gibi değerler kümülatif yükleme sayaçlarıdır, anlık VRAM doluluğu değildir. Temel profilde bütçe `15339 MB`, anlık tepe `15280 MB` (16 GB kart) olarak kaydedilmiştir. Ayrıntı ve tüm uyarılar: [docs/VALIDATION.md](docs/VALIDATION.md).

---

## Bilinen sınırlar

- Varsayılan DXR **NO-GO**: `NO_SLAB` ile tek koşular temiz olsa da `56.7 sn` ve `~57 sn` oturumlarda `0x887A0006` tekrarlandı; kök neden slab yaşam döngüsü.
- Koyu/az aydınlatmalı sahneler hâlâ gölgeleri ezmektedir; tonemapping/ortam düzeltmesi sürüyor.
- Warp64 `CS 2761/2763` (2 TGSM sınırı) ve bağımsız MS `8694/8765` bilinen sayaçlardır; 71 program linked doğrulamayla geçerlidir.
- Yükleme anlarında p99 değerleri yüksek kalabilir (`745.8 ms` soak, `1316 ms` 13B temeli).
- 8 GB VRAM ve AMD tarafı bu oturumda doğrulanmadı; ilgili anahtarlar varsayılan kapalı.
- Derleme, test ve policy kapıları temiz olsa da `clippy` taban uyarı sayısı `71`'dir (yeni uyarı yok).

Ayrıntı: [docs/KNOWN-LIMITS.md](docs/KNOWN-LIMITS.md).

---

## Dokümantasyon

| Belge | İçerik |
|---|---|
| [docs/architecture.md](docs/architecture.md) | Katmanlar, import çözümü, shader hattı, önbellek |
| [docs/VALIDATION.md](docs/VALIDATION.md) | Kapılar, ölçüm yöntemi, dalga dalga ham sonuçlar |
| [docs/SWITCHES.md](docs/SWITCHES.md) | Opt-in anahtarlar, varsayılanlar, donanım kararları |
| [docs/KNOWN-LIMITS.md](docs/KNOWN-LIMITS.md) | Açık riskler ve NO-GO kararları |
| [docs/asset-policy.md](docs/asset-policy.md) | Sıfır-varlık kuralı ve zorunlu istisna |
| [LEGAL.md](LEGAL.md) | Uyumluluk bildirimi, krediler, sorumluluk reddi |

---

## Lisans ve kaynaklar

GNU General Public License v3.0 veya sonrası ([LICENSE](LICENSE)); ek bilgiler [LEGAL.md](LEGAL.md) içindedir. Teknik fikirler kamuya açık referans projelerinin kaynaklarından derlenmiştir; tek tek proje veya kişi bazında liste tutulmaz, kredi kayıtları `LEGAL.md` ve commit mesajlarındaki atıflarda saklanır.

> Hayran yapımı ve resmî olmayan bu proje, konsol üreticisi veya başlık sahibiyle bağlantılı değildir. Telifli dosya barındırmaz, bağlamaz ve dağıtmaz.
