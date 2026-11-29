# Anahtarlar ve varsayılan felsefesi

## İlke

Bu projede "varsayılan" kelimesi kanıtlı güvenlik anlamına gelir. Bir optimizasyon yalnızca şu koşulların tamamı karşılanırsa varsayılana alınır:

1. Aynı donanımda, aynı görev penceresinde, alternatif A/B koşuları yapılmış;
2. Medyan FPS ve medyan frame time'da tutarlı iyileşme görülmüş;
3. p99 ve %1 low kötüleşmemiş veya iyileşme net biçimde üstün olmuş;
4. `translate --validate` sayaçlarında regresyon yok;
5. Hata sayacı (`0x887A0006`, `DEVICE_REMOVED`, `panic`, `first-chance`, `ERROR`) sıfır;
6. 8 GB VRAM / AMD gibi farklı sınıflarda doğrulama yapılmış ya da değişiklik o sınıflara özel olarak sınırlandırılmış.

Bu koşullardan biri eksikse anahtar `VICTORY_*` olarak kalır ve varsayılan kapalı / mevcut davranışta bırakılır. Donanım sınıfı algılanamadığında en muhafazakâr yol seçilir. Kullanıcı bir anahtarı elle açarsa mevcut değeri korunur; raporlanan karar yalnızca varsayılan içindir.

## Donanım algılama

| Mekanizma | Yer | Etkisi |
|---|---|---|
| AVX2 tespiti | `apps/victory/src/run.rs` | CPU yolu ve güvenlik kontrolü |
| Adaptör adı / VRAM sınıfı | `victory-hle::streamline`, `victory-gpu` | Upscaler/frame generation önerisi, bütçe kararı |
| Wave genişliği | `VICTORY_HOST_WAVE` (32/64) | Compute lowering; RDNA için ayrı `VICTORY_HOST_RDNA` |
| Doku üst sınırı | `VICTORY_TEXTURE_MAX_SIZE` | Düşük VRAM profilleri için opt-in |
| Bütçe basıncı | `VICTORY_ARENA_LINE`, `VICTORY_ARENA_BUDGET`, `VICTORY_PRESSURE_CARD_PERCENT` | Yeni portlar opt-in, varsayılan davranış korunur |

Donanım tespiti tek başına varsayılan değiştirmez. Örneğin düşük VRAM sınıfı için önerilen `cap=2048` ayarı Dalga 8'de `11.4 → 12.9 FPS` iyileştirme göstermesine rağmen eşzamanlı VRAM tepe ölçülemediği için opt-in kalmıştır.

## Anahtar tablosu

| Anahtar | Varsayılan | Karar / kanıt |
|---|---|---|
| `VICTORY_DXR` | **kapalı** | Varsayılan açık yol `57.2 sn` / `56.7 sn` içinde `0x887A0006` verdi → **NO-GO** |
| `VICTORY_DXR_NO_SLAB` | kapalı | `NO_SLAB` ile 211.9 sn temiz koşu oldu; 11S.5'te 3/3 koşu tekrar düştü → geçici çözüm, varsayılan değil |
| `VICTORY_TEXTURE_MAX_SIZE` | kapalı | Dalga 8: `11.4 → 12.9 FPS`, `88.7 → 77.5 ms`; VRAM tasarrufu doğrudan kanıtlanmadı → opt-in |
| `VICTORY_BVH_INPUT_SKIP` | kapalı | `14.6 → 14.9 FPS` (gürültü); yukarı akışın iddia ettiği kazanım tekrarlanmadı |
| `VICTORY_ASK_RESERVATION` | kapalı | `14.1 → 14.2 FPS` (gürültü) |
| `VICTORY_BURY_ASIDE` | kapalı | `11.4 / 11.8 → 19.4 FPS` tutarlı kazanım; tam DXR matrisi yapılmadı → opt-in |
| `VICTORY_LAND_ASIDE` | kapalı | `15.3 → 16.0 FPS`, `65.2 → 62.6 ms`; gürültü seviyesinde → opt-in |
| `VICTORY_PORT_GUARD` | kapalı | Tek başına `12.3 FPS` (18.2 tabana karşı) → **NO-GO**, kod korundu |
| `VICTORY_PORT_JOURNAL` | kapalı | Tek başına `13.0 FPS` → **NO-GO**, kod korundu |
| `VICTORY_WATCH_APART` | **yok** | `1.0 FPS / 1024.1 ms` → temiz revert, switch kaldırıldı |
| `VICTORY_PORT_CONSTANTS` | kapalı | D koşusunda `12.7 FPS`; 8 GB kart riski nedeniyle genel varsayılan kapalı |
| `VICTORY_LIBRARY_BATCH` | açık | İzolasyonda `14.9 vs 14.8 FPS`, p99 `276 vs 341 ms` → korundu |
| `VICTORY_LIBRARY_STORE_LATER` | **kapalı** | p99 iyileşti (`209 ms`) ama medyan `14.8 → 13.7 FPS` → opt-in |
| `VICTORY_LIBRARY_SAVE_S` | `20 sn` | `=adaptive` medyanı `14.8 → 13.6 FPS` düşürdü → opt-in |
| `VICTORY_LIBRARY_KEEP_MB` | açık | Yalnızca koşu sonunda çalışır, medyan etkisi yok |
| `VICTORY_TEXTURE_ROOM_EXACT` | kapalı | Varsayılan açık denemesi medyanı düşürdü; eski blok sayımı geri getirildi → opt-in |
| `VICTORY_ARENA_LINE` | kapalı | Yeni port, medyan kanıtı yok → opt-in |
| `VICTORY_ARENA_BUDGET` | kapalı | Yeni port, medyan kanıtı yok → opt-in |
| `VICTORY_PRESSURE_CARD_PERCENT` | kapalı | 13B.2 koşusunda p99 `266 ms`, medyan `12.9 FPS` → opt-in |
| `VICTORY_READBACK_POOL` | kapalı | Son iki GPU commit'inden biri; henüz canlı A/B kanıtı yok → opt-in |
| `VICTORY_SUBMIT_CORE` | açık (pinleme) | Tüm temiz koşularda fiziksel çekirdek pinlemesi logda doğrulandı |
| `VICTORY_HOST_WAVE` | profil ayarı | W32/W64 validate kapıları her turda çalıştırıldı; 2 TGSM bilinen açık |
| `VICTORY_AMBIENT_FLOOR` | `0.42` (profil) | Koyu sahne hafifletmesi; sorun tam çözülmedi → [KNOWN-LIMITS.md](KNOWN-LIMITS.md) |

`VICTORY_TEXTURE_ROOM_EXACT`, `VICTORY_ARENA_LINE`, `VICTORY_ARENA_BUDGET`, `VICTORY_PRESSURE_CARD_PERCENT`, `VICTORY_BURY_ASIDE` ve `VICTORY_LAND_ASIDE` için karar gerekçesi aynıdır: birim testleri ve kapılar temiz olsa bile median kanıtı yoksa varsayılan değişmez.

## Varsayılan değişikliklerin maliyeti

Dalga 13A.4 library portunun p99'u `392.2 → 130.7 ms` iyileştirdiği, buna karşılık medyan FPS'i düşürdüğü kaydedildi. 13B'de `STORE_LATER` ve adaptif `SAVE_S` bu nedenle varsayılandan çıkarıldı; `BATCH` ve `KEEP_MB` korundu. Bu örnek, "tek bir metriğin iyileşmesi varsayılan açmak için yeterli değildir" kuralının somut sonucudur.

## Yeni bir anahtar eklerken

1. Değişiklik atomik bir commit olsun ve `Based-on:` atfı varsa `LEGAL.md` güncellensin.
2. Tüm kapılar çalıştırılsın; `translate` sayaçları korunsun.
3. A/B koşuları aynı görev penceresinde, en az 120 sn, alternatif sırayla yapılsın.
4. Medyan, %1 low, p99 ve hata sayıları rapora yazılsın.
5. Kanıt yoksa anahtar varsayılan kapalı bırakılsın ve gerekçesi bu belgeye eklensin.
