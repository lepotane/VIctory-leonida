# v0.7.0 — Snapshot release

Kaynak anlık görüntüsü. Bu etiket, yürütülebilir dosya veya indirilebilir paket içermez; yalnızca git geçmişindeki kaynak kod ve dokümantasyondur. Kullanıcı kendi yasal konsol derlemesini kendisi sağlar; bu depoda telifli dosya, anahtar, doku veya ikili yoktur.

## Bu anlık görüntüde ne var?

- Windows 11 x64 için PE yükleme, HLE çalışma zamanı, D3D12 çevirisi ve DXIL shader dönüşümü.
- Dokuz platform crate'i ve komut satırı uygulaması; `cargo xtask policy` ile zorunlu sıfır-varlık denetimi.
- Türkçe README ve mimari/doğrulama/anahtar/sınır dokümanları.
- Deneysel iyileştirmelerin tamamı `VICTORY_*` anahtarlarıyla opt-in; güvenli varsayılanlar korunuyor.
- Bu turda yayımlanan son iki GPU değişikliği (doku geri-okuma havuzu ve fiziksel sayfa geçici RT paylaşımı) de opt-in'dir ve henüz canlı A/B kanıtı içermez.

## Doğrulama özeti

Donanım: Ryzen 9 9950X3D + RTX 4060 Ti 16 GB (`621.40`) + 64 GB RAM, Windows 11 x64. Profil: Series-S, 1920×1080 SDR. Tüm rakamlar projenin kendi dalga raporlarından alınmıştır; başka projelerin iddiaları ölçüm olarak kullanılmamıştır.

| Kapı | Sonuç |
|---|---|
| translate (W32) | `26177/26177` program, VS/PS `14259/14259`, CS `2763/2763`, MS `8694/8765` |
| translate (W64) | CS `2761/2763` (2 bilinen TGSM sınırı) |
| `translate --linked` | aşırı boyutlu **71/71** mesh programı eşleşen pixel shader ile geçerli |
| Birim testleri | shader `353/0`, gpu `492/0`, hle `183/0` |
| Canlı kapılar | 10/10 `EXITCODE=0` |
| Asset policy | `296 files ok`, `policy=0` |

Uzun koşu örnekleri (birikimli kazanç değil, ayrı oturumlar):

- Dalga 12: `361.8 sn` toplam / **312 sn kesintisiz oynanış**, medyan **15.3 FPS**, **65.5 ms/frame**, p99 **745.8 ms**, RAM WS/commit `32.64 / 41.46 GB`, sıfır aygıt hatası.
- Dalga 13B düzeltilmiş temel: `186.3 sn` / `128 sn` oynanış, **13.0 FPS**, **77.8 ms**, p99 **1316.0 ms**; `BURY_ASIDE` + `LAND_ASIDE` ile p99 **276.3 ms**, medyan nötr → opt-in korundu.
- 13A library p99 iyileşmesi: **392.2 → 130.7 ms**; medyan FPS maliyeti nedeniyle `STORE_LATER` varsayılandan çıkarıldı.
- 13A'da `WATCH_APART` tek başına **1.0 FPS / 1024.1 ms** verdiği için temiz revert edildi.

## Bilinen sınırlar

- Varsayılan DXR **NO-GO**: `~57 sn` ve `56.7 sn` oturumlarda `0x887A0006` tekrarlandı; `NO_SLAB` tek başına güvenilir çözüm değil.
- Koyu/az aydınlatmalı sahneler, yükleme kaynaklı yüksek p99 değerleri, W64'te 2 TGSM sınırı ve 8 GB/AMD tarafında kapsamlı A/B eksikliği sürüyor.
- `clippy` taban uyarı sayısı `71` (yeni uyarı yok); bazı zamanlamaya duyarlı gpu testleri yük altında geçici takılabiliyor.
- Kümülatif yükleme sayaçları anlık VRAM doluluğu değildir; anlık tepe için güvenilir kayıt `15280 / 15339 MB`'tir.

## Kapsam notu

Bu etiket şu andaki durumun kaynak anlık görüntüsüdür. Paralel çalışma devam ediyorsa, sonradan gelen değişiklikler ayrı commit'lerle ana dala eklenir ve bu notlar güncellenmez; dolayısıyla etiket tek bir doğrulanmış kesiti temsil eder.

Hayran yapımı, resmî olmayan, bağımsız bir araştırma projesidir; konsol üreticisi veya başlık sahibiyle ilişkisi yoktur. Telifli dosya barındırmaz, bağlamaz veya dağıtmaz.
