<div align="center">

# 🟦 VIctory-leonida 🟦

### 🧩 Windows için açık kaynaklı konsol uyumluluk katmanı · kaynak kod + dokümantasyon

🟢 `GPL-3.0-or-later` &nbsp; 🟦 `Rust 2024` &nbsp; 🟪 `Windows 11 x64` &nbsp; 🟩 `D3D12 / DXIL` &nbsp; 🟧 `clean-room` &nbsp; ⬜ `ikili içermez`

**Diller / Translations / 语言 / Языки:**
[🇬🇧 English](../README.md) · [🇹🇷 Türkçe](README.tr.md) · [🇨🇳 中文](README.zh.md) · [🇷🇺 Русский](README.ru.md)

</div>

> ### 📌 Bir bakışta
>
> | 🧱 Crate | 🧪 Birim testi | ✅ Canlı kapı | 📐 Translate (W32) | 🔗 Linked shader | 🛡️ Asset policy |
> |:---:|:---:|:---:|:---:|:---:|:---:|
> | **9 + CLI + xtask** | `354/0` · `505/0` · `183/0` | **10/10** | `26177/26177` | **71/71** | `policy=0` · 301 dosya |
>
> **312 sn kesintisiz oynanış · 15.3 FPS medyan · 65.5 ms medyan kare · 745.8 ms p99 · 0 aygıt hatası.**

> ⚖️ **Yasal uyarı — [LEGAL.md](../LEGAL.md):** yalnızca kaynak kod ve dokümantasyon. Hedef başlığa ait dosya, yürütülebilir, anahtar, doku, shader, ekran görüntüsü veya ikili döküm yoktur. `.gitignore` ve `cargo xtask policy` bunu zorunlu kılar ([asset-policy.md](asset-policy.md)). Kullanıcı kendi yasal konsol derlemesini sağlar ve depo dışında tutar. Resmî olmayan, hayran yapımı araştırma; konsol üreticisi veya başlık sahibiyle ilişki yoktur.

---

## 🎯 Ne yapar?

Konsol için derlenmiş bir programı Windows'ta yerel x86-64 kodu olarak çalıştırır. Çalışma zamanı başlığın kullandığı konsol sistem çağrılarını uygular, grafik komutlarını ve shader'ları host D3D12'ye çevirir, sıkıştırılmış doku/ses biçimlerini çözer ve türetilmiş veriyi depo dışındaki önbelleğe yazar.

| 🏷️ Özellik | 📝 Açıklama |
|---|---|
| **Sıfır varlık** | Depoda telifli dosya yok; her şey kullanıcının kendi dosyalarından üretilir |
| **Katmanlı tasarım** | Platform kodu başlığa özel koddan ayrılmıştır; çoğu crate herhangi bir konsol başlığıyla test edilebilir |
| **Güvenli varsayılanlar** | Deneysel iyileştirmeler opt-in'dir; donanım sınıfı kanıtı olmadan varsayılan değişmez |
| **Doğrulanabilir kapılar** | Derleme, birim testleri, translate sayaçları, asset policy ve uzun canlı koşular birlikte kaydedilir |
| **Tek ön yüz** | `victory` komut satırı; harici başlatıcı veya kurulum gerekmez |

---

## 🏗️ Mimari

```text
kullanıcı dosyaları (her zaman depo dışı)   uyumluluk katmanı
─────────────────────────────────────────   ──────────────────────────────────────────
başlık dosyaları ────────────────────────► victory-pipeline + victory-game
                                           (victory-formats, victory-shader)
                                                      │
                                                      ▼
                                           cache_dir: dönüştürülmüş veri
                                                      │
başlık programı ──► victory-loader ─────► başlık kodu (yerel x86-64)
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

> 💡 Shader'lar **pipeline oluşturulduğu anda**, baytlar nereden gelmiş olursa olsun (çalıştırılabilir, arşiv, bellek) çevrilir. Ön ısınma yalnızca önbelleği doldurur; doğruluk garantisi değildir.

| 📦 Crate | 🛠️ Görev |
|---|---|
| `victory-core` | yapılandırma, depo-dışı yol zorunluluğu, günlükleme |
| `victory-pe` | salt-okunur PE32+ ve import kütüphanesi analizi |
| `victory-loader` | görüntü hazırlama, eşleme, bağlama, TLS, çökme raporu |
| `victory-hle` | konsol API uygulamaları, host geçiş politikası, sanal sürücü |
| `victory-gpu` | D3D12.X nesneleri, komut listeleri ve GPU belleği → host D3D12 |
| `victory-shader` | konsol shader kapları → host shader; yapılandırma ve doğrulama |
| `victory-formats` | doku yerleşimleri, detiling, BCPack, ses codec'leri |
| `victory-pipeline` | dönüştürücü arayüzü, içerik adresli önbellek |
| `victory-game` | başlığa özel biçimler, derleme kimlikleri, kancalar |
| `apps/victory` | komut satırı ön yüz (`run`, `census`, `translate`, `replay`, …) |
| `xtask` | asset policy denetimi, git kancası kurulumu |

📄 Ayrıntı: [architecture.md](architecture.md).

---

## ⚙️ Kurulum ve derleme

### ✅ Ön koşullar

- Windows 10/11 x64, AVX2 işlemci, Shader Model 6.6 ve mesh shader destekli D3D12 GPU
- Rust araç zinciri (`rust-toolchain.toml` sabitler) + MSVC C++ Build Tools ve Windows SDK
- 64 GB sistem RAM'i önerilir; 16 GB VRAM sınıfı kart test edilen profildir

### 🔨 Derleme

```powershell
git clone https://github.com/lepotane/VIctory-leonida.git
cd VIctory-leonida
cargo build --release --locked -p victory
cargo xtask install-hooks        # pre-commit: cargo xtask policy --staged
```

> ⏳ İlk derleme uzun sürer; çoğu zaman CPU ve shader çalışmasıdır. `cargo xtask policy` dosyaları allowlist'e göre denetler: kayıtlı kapıda **305 dosya, 0 ihlal**.

### 🚀 Yapılandırma ve çalıştırma

```powershell
copy victory.example.toml victory.toml   # git tarafından yok sayılır
# victory.toml içinde game_dir değerini kendi dosyalarının olduğu depo-dışı klasöre ayarla
$env:VICTORY_GAME_DIR = 'D:\my-own-files\build'
.\scripts\windows\play-rtx-1080p.ps1
```

> 🔒 `victory.toml` ve ortam değişkenleri yalnızca sana ait yolları tutar; hiçbiri depoya girmez. Türetilmiş veri `cache_dir` altında, depo dışındadır. `scripts/windows/` yardımcı betikleri profil, ısınma ve çerçeve üretimi ayarlarını içerir; indirilebilir paket veya başlatıcı bu depoda yoktur.

---

## 🎮 Kontroller, menüler ve kare zamanlama

| ⌨️ Kontrol | 🧾 Ne yapar |
|---|---|
| **F1** | Ayar menüsü (DLSS, çerçeve üretimi, sınırlar, HDR, fare ve klavye) |
| **F3** | İstatistik paneli: FPS/ms, üretilen kareler, GPU/submit/copy-back süresi, RAM/VRAM |
| **Alt+R** | NVIDIA katmanı, gerçek çıktı FPS |
| **Fare ve klavye** | İsteğe bağlı profil (`VICTORY_MNK`), varsayılan kapalı |

> 🎛️ F1 menüsü `%LOCALAPPDATA%\victory\victory-settings.txt` dosyasına kaydeder; her başlangıçta oyun ayarlarının üstüne uygulanır. Varsayılanlar: DLSS `quality`, çerçeve üretimi `0` (OFF); `auto` çerçeve üretimi tipi RTX 40+ üzerinde DLSS FG, aksi halde FSR 3 (2X) seçer. NVIDIA/AMD çalışma zamanı dosyaları satıcılar tarafından sağlanır, depoda yoktur (`victory get-dlss`, `victory get-fsr`). Smooth Motion sürücü seviyesinde bir NVIDIA seçeneğidir: çerçeve üretimiyle birlikte ve yaklaşık 18-20 temel FPS altında kapalı tutulmalıdır. Ayrıntılar: [docs/CONTROLS.md](CONTROLS.md).

---

## ✅ Doğrulama kapıları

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

| 🔬 Kapı | 📈 Son kayıtlı durum |
|---|---|
| `translate --validate` (W32) | program `26177/26177`, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| `translate --validate` (W64) | CS `2761/2763` (bilinen 2 TGSM sınırı), MS `8694/8765` |
| `translate --linked` | aşırı boyutlu **71/71** mesh programı, pixel shader ile 32768 bayt içinde geçerli |
| DXR durumu | `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software`; varsayılan açık değil |
| `translate --validate` (`VICTORY_PORT_CBV=1` açık) | W32 ile aynı sayaçlar (`26177/26177`, CS `2763/2763`); shader regresyonu yok |
| `translate --validate` (`VICTORY_PORT_RT=1` açık) | kapalıyken eski yol değişmedi; opt-in submit yolu shader tablolarını değiştirmiyor |
| Birim testleri (son tur) | shader `367/0`, gpu `523/0`, hle `183/0` |
| Asset policy | `313 files ok`, `policy=0` |
| `translate --validate` süresi (sıcak, eşleştirilmiş) | taban `67.9 s` -> Dalga 13C-1 `63.3 s` |
| Canlı kapılar | 10/10 kapı `EXITCODE=0` |

> 📐 **Ölçüm tanımı:** bağımsız `translate --validate` sayacı tasarım gereği `8694/8765` kalır; 71 program yalnızca pixel shader ile bağlandığında doğrulanır. Keyfi eşleştirme spekülatif olacağından yapılmamıştır. Bkz. [VALIDATION.md](VALIDATION.md).

---

## 🎚️ Opt-in anahtar felsefesi

Yeni bir optimizasyon, aynı donanım ve aynı sahne penceresinde alternatif A/B koşularıyla medyan ve p99'da tutarlı iyileşme gösterdiğinde varsayılana alınır. Medyan kanıtı olmayan, yalnızca p99'u iyileştiren veya farklı donanım sınıfında doğrulanmamış değişiklik `VICTORY_*` anahtarında kalır. Donanım sınıfı belirlenemediğinde muhafazakâr yol seçilir; 8 GB VRAM ve AMD yolları bu oturumda ölçülmediği için varsayılanlar değişmedi.

🟢 `VICTORY_TEXTURE_MAX_SIZE` · 🟢 `VICTORY_BVH_INPUT_SKIP` · 🟢 `VICTORY_ASK_RESERVATION` · 🟢 `VICTORY_BURY_ASIDE` · 🟢 `VICTORY_LAND_ASIDE` · 🟢 `VICTORY_PORT_GUARD` · 🟢 `VICTORY_PORT_JOURNAL` · 🟢 `VICTORY_TEXTURE_ROOM_EXACT` · 🟢 `VICTORY_ARENA_LINE` · 🟢 `VICTORY_ARENA_BUDGET` · 🟢 `VICTORY_PRESSURE_CARD_PERCENT` · 🟢 `VICTORY_ALIAS_RT` · 🟢 `VICTORY_READBACK_POOL` · 🟢 `VICTORY_BAR_SMART_MB` · 🟢 `VICTORY_PORT_CBV` · 🟢 `VICTORY_PORT_RT` · 🔴 `VICTORY_DXR` (varsayılan kapalı)

📄 Tam liste, varsayılanlar ve gerekçeler: [SWITCHES.md](SWITCHES.md).

---

## 📊 Performans: yöntem ve gerçek sonuçlar

**Test makinesi:** Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB (sürücü `621.40`) + 64 GB RAM, Windows 11 x64.
**Profil:** Series-S, 1920×1080 SDR, `victory-submit` fiziksel çekirdeğe sabitlenmiş.
**Yöntem:** kayıtlı girişler, koşu başına en az 120 sn (soak 300+ sn), `draws/frame` eşiğiyle dünya pencereleri; aynı oturumda medyan FPS, medyan ms, p99 ve kümülatif sayaçlar.

> ⚠️ Oturumlar farklı günlerde, farklı sahne/önbellek/termal pencerelerinde yapıldı. Satırlar **birikimli kazanç değil**, ayrı ayrı gözlemlerdir.

| 🕒 Oturum | ⏱️ Süre / oynanış | 🎯 Medyan FPS | ⏱️ Medyan ms | 📉 p99 ms | 📝 Not |
|---|---|---:|---:|---:|---|
| Temel 1080p (`v0.1.0`) | 8/15 örnek | `16.5 → 19.4` | `65.1 → 58.4` | — | Aynı oturumda öncesi/sonrası; GPU `9.1 → 6.4 ms` |
| Dalga 6 | `211.9 sn` | `15.7` (oturmuş `~20.2`) | `65.3` | `6658.6` | p99 tek yükleme spike'ı |
| Dalga 8 doku üst sınırı (opt-in) | `211.8 sn` | `11.4 → 12.9` | `88.7 → 77.5` | `1914.2 → 373.4` | VRAM tasarrufu doğrudan kanıtlanamadı |
| Dalga 9 translator doğruluğu | `211.3 / 211.4 sn` | `16.6 → 14.8` | `60.2 → 67.8` | `677.1 → 644.1` | Sıcak önbellek + sahne kayması; sistematik regresyon yok |
| Dalga 10 (SDR / DXR+`NO_SLAB`) | `211.9 sn` | `11.3` / `19.4` | `88.9` / `53.1` | `731.8` / `178.4` | Varsayılan DXR 57.2 sn'de düştü → **NO-GO** |
| Dalga 11S.2b (71 eşleşme) | `145.6 sn × 2` | `21.0 → 20.9` | `48.1 → 47.8` | `2256.8 → 209.4` | Gürültü seviyesinde; p99 yükleme anına bağlı |
| Dalga 11S.4 (`BURY_ASIDE`, opt-in) | `~212 sn × 4` | `11.4 / 11.8 → 19.4` | — | — | Tutucu kazanım; tam DXR matrisi yapılmadı |
| Dalga 11S.5 (`LAND_ASIDE`, opt-in) | `~213 sn × 4` | `15.3 → 16.0` | `65.2 → 62.6` | `915.6` (açık) | Gürültü seviyesinde; varsayılan açılmadı |
| **Dalga 12 ana soak** | `361.8 sn` / **312 sn oynanış** | **`15.3`** | **`65.5`** | **`745.8`** | RAM WS `32.64 GB`, commit `41.46 GB`; 0 hata |
| Dalga 13A tekrar temel (A2) | `180 sn` | `18.2` | `55.2` | `392.2` | Library p99 `130.7 ms`; medyan maliyeti var |
| Dalga 13B düzeltilmiş temel | `186.3 sn` / `128 sn` | `13.0` | `77.8` | `1316.0` | `BURY_ASIDE`+`LAND_ASIDE` ile p99 `276.3 ms` |
| Dalga 13B simüle 8 GB | `121.3 sn` / `72 sn` | `20.5` | `48.9` | `200.5` | **Farklı görev penceresi**, karşılaştırılamaz |
| **Dalga 13B-2** (`ALIAS_RT` / `READBACK_POOL`, opt-in) | `~187 sn` / `135-141 sn` | `19.4 → 19.6 / 19.4` | `51.5 → 51.0 / 51.6` | `1318.6 → 279.0 / 381.2` | A → B (alias) / C (alias+havuz+aside); 300 aliased RT / 388 MB kazanç, 5707 readback reuse; 0 hata |
| **Dalga 13B-3** (`BAR_SMART_MB` / `PORT_CBV`, opt-in) | `~187 sn` / `135-141 sn` | `20.1 → 20.0 / 19.3 / 20.1` | `49.7 → 50.0 / 51.7 / 50.2` | `1523.6 → 318.0 / 338.3 / 477.9` | A → B (ReBAR) / C (port 5) / D (stacked); ısı kaynaklı taşıma ve yerinde CBV bu sahnede tetiklenmedi, kanıtlı kazanç yok; 0 hata |
| Dalga 13B-3 tekrar temel (A2) | `186.4 sn` / `138 sn` | `18.5` | `55.7` | `931.0` | Aynı ikili, anahtarlar kapalı; `18.5-20.1 FPS` temel dağılımı B/C farklarını gürültü seviyesinde bırakıyor |
| **Dalga 13B-4** (`PORT_RT` opt-in, evrensel kalkanlar varsayılan) | `~187 sn` / `127-137 sn` | `15.2 → 17.1 / 16.7 / 19.7` | `71.8 → 58.6 / 61.0 / 50.7` | `1020.2 → 291.3 / 176.6 / 169.8` | A → B (Port RT) / C (`PORT_CONSTANTS`+`PORT_CBV`) / D (stacked); Port RT sayaçları `0.00`, CBV yerinde tablo `0`; kanıtlı switch kazancı yok; kalkanlar temiz, 0 hata |

> 💾 **VRAM notu:** loglardaki `78,786 MB` ve `107,776 MB` kümülatif yükleme sayaçlarıdır, anlık VRAM kullanımı değildir. Bütçe `15339 MB`, 16 GB kartta anlık tepe `15280 MB`. Uyarılar: [VALIDATION.md](VALIDATION.md).

---

## ⚠️ Bilinen sınırlar

- 🔴 Varsayılan DXR **NO-GO**: `NO_SLAB` ile ve olmadan `56.7 sn` / `~57 sn` oturumlarda `0x887A0006` tekrarladı; kök neden slab yaşam döngüsü.
- 🟠 Koyu/az aydınlatmalı sahneler gölgeleri ezmeye devam ediyor; tonemapping/pozlama çalışması sürüyor.
- 🟠 Wave64 `CS 2761/2763` (2 TGSM sınırı) ve bağımsız MS `8694/8765` bilinen sayaçlardır; 71 program yalnızca linked doğrulamayla geçerlidir.
- 🟠 Yükleme anlarında p99 yüksek kalabilir (`745.8 ms` soak, `1316 ms` 13B temeli).
- 🟡 8 GB VRAM ve AMD yolları doğrulanmadı; ilgili anahtarlar kapalı.
- 🟡 13B-3 opt-in'leri varsayılan değil: `VICTORY_BAR_SMART_MB=512` ölçülen pencerede nötr, `VICTORY_PORT_CBV=1` küçük medyan maliyetliydi; ısı kaynaklı pencere taşıması ve yerinde CBV yolu bu sahnede tetiklenmedi.
- 🟡 13B-4 `VICTORY_PORT_RT=1` aktivasyonu loglandı fakat tüm sayaçlar `0.00` kaldı; opt-in ve kapalı. `PORT_CONSTANTS=1` ile port 1 yerinde çalıştı (185 MB), `PORT_CBV` ise yine `0` yerinde tablo bildirdi. Kalkanlar varsayılan güvenlik korumasıdır, performans iddiası değildir.
- 🟡 Statik kapılar temiz, ancak `clippy` tabanı `63` kaynak uyarıdır (yeni uyarı yok).

📄 Ayrıntı: [KNOWN-LIMITS.md](KNOWN-LIMITS.md).

---

## 📚 Dokümantasyon

| 📄 Belge | 🧾 İçerik |
|---|---|
| [architecture.md](architecture.md) | Katmanlar, import çözümü, shader hattı, önbellek |
| [CONTROLS.md](CONTROLS.md) | F1 menüsü, F3 paneli, DLSS/FSR 3, Smooth Motion, fare ve klavye |
| [VALIDATION.md](VALIDATION.md) | Kapılar, ölçüm yöntemi, dalga dalga ham sonuçlar |
| [SWITCHES.md](SWITCHES.md) | Opt-in anahtarlar, varsayılanlar, donanım kararları |
| [KNOWN-LIMITS.md](KNOWN-LIMITS.md) | Açık riskler ve NO-GO kararları |
| [asset-policy.md](asset-policy.md) | Sıfır-varlık kuralı ve tek belgelenmiş istisna |
| [LEGAL.md](../LEGAL.md) | Uyumluluk bildirimi, krediler, sorumluluk reddi |

🔤 Bu README'nin çevirileri: [🇬🇧 English](../README.md) · [🇨🇳 中文](README.zh.md) · [🇷🇺 Русский](README.ru.md).

---

## 🙏 Krediler

Bu fork'a başka açık kaynaklı çalışmalardan kod ve fikirler girdi. Kod uyarlanan her commit bir `Based-on:` satırı taşır; tam kayıt [LEGAL.md](../LEGAL.md) bölüm 7'de durur. Aşağıdaki liste kısa bir özetidir, onların çalışmaları üzerine bir lisans vermez.

**Bu fork'a uyarlanan kod**

- `trustno1-coder/VIctory-NVIDIA` (`git.gtahub.st` aynası) - compute iş hattı bekleme tavanı, skaler min/max karşılaştırması, doku alanı ve arena bütçeleri, geçici RT örtüşmesi, iş hattı kütüphanesi toplu yazımı.
- `DoubleGhosty/cool_fox` - görüntü sorgusu sınırları, host dalgası yeniden çevirisi, render port 6 ve 7, geri okuma tampon havuzu, küçük kaynak yoklamaları, render port 5 sabit tampon okumaları.
- `ZigZagBoi1/ScarlettPort` - BVH girdi atlaması, yazma izleme rezervasyonu, emekli/yerleşen listeler için yardımcı iş parçacığı, 32 KiB üstü mesh-pixel bağlantısı.
- `Fayberr/Victory-United` - opt-in doku boyutu sınırı.
- `Itsbatt-victory-unified` - port 7 günlük çalışmasının bir bölümü.
- `flamingo` - iş hattı kütüphanesi toplu yazımı ve engellemeyen kayıtlar.
- `brothernog-rota` - maliyet tabanlı akıllı ReBAR pencere yerleşimi.
- `mavis140-mavis-9070xt` - kart baskısı boşta bekleme kapısı.

**Yalnızca referans (fikirler danışıldı, kod kopyalanmadı)**

`Marvisak/VIctory` · `maren-halv/VIctory-DXR` · `avatarmanz/VIctory-7900XTX` · `Belobug/VIctory-Belobug-AMD` · `realblastex/flamingo` · `LoverCatys/ruff-lab` · `uiliannn/VItoriaBr` · `codec-d/cool_fox` · `voidopcode/vilocity` · `crossducking/RAZDA4A-XEN` · `4lwayz/portwatch-vi` (gönderim kanalı) · `proneonn-Vertex` (yan yana yazma izleme sorguları burada denendi ve geri alındı; Zen komut öykünmesi zaten vardı).

**Pakete dahil olmayan çalışma zamanı bileşenleri**

NVIDIA Streamline / DLSS / kare üretimi ve AMD FSR 3 dosyaları, kullanıcının sağladığı bir klasörden çalışma zamanında yüklenir; bu depoda değildir. Microsoft D3D12 çalışma zamanı da gerektiğinde ayrıca alınır.

---

## 🧾 Lisans ve kaynaklar

GNU General Public License v3.0 veya sonrası ([LICENSE](../LICENSE)); ek bilgi [LEGAL.md](../LEGAL.md). Kodun ve fikirlerin arkasındaki projeler ve kişiler yukarıdaki Krediler bölümünde listelenir; commit başına tam kayıtlar `LEGAL.md` ve `Based-on:` satırlarındadır.

> 🚫 Resmî olmayan, hayran yapımı. Konsol üreticisi veya başlık sahibiyle ilişki yoktur. Telifli dosya barındırılmaz, bağlanmaz ve dağıtılmaz.
