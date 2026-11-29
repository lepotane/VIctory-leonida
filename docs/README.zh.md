<div align="center">

# 🟦 VIctory-leonida 🟦

### 🧩 Windows 开源主机兼容层 · 仅源代码与文档

🟢 `GPL-3.0-or-later` &nbsp; 🟦 `Rust 2024` &nbsp; 🟪 `Windows 11 x64` &nbsp; 🟩 `D3D12 / DXIL` &nbsp; 🟧 `clean-room` &nbsp; ⬜ `不含二进制文件`

**语言 / Translations / Diller / Языки:**
[🇬🇧 English](../README.md) · [🇹🇷 Türkçe](README.tr.md) · [🇨🇳 中文](README.zh.md) · [🇷🇺 Русский](README.ru.md)

</div>

> ### 📌 一览
>
> | 🧱 Crate | 🧪 单元测试 | ✅ 实机关卡 | 📐 Translate (W32) | 🔗 链接着色器 | 🛡️ 资产策略 |
> |:---:|:---:|:---:|:---:|:---:|:---:|
> | **9 + CLI + xtask** | `354/0` · `505/0` · `183/0` | **10/10** | `26177/26177` | **71/71** | `policy=0` · 305 个文件 |
>
> **312 秒不间断游玩 · 15.3 FPS 中位数 · 65.5 ms 中位帧时 · 745.8 ms p99 · 0 次设备移除错误。**

> ⚖️ **法律声明 — [LEGAL.md](../LEGAL.md)：** 本仓库仅含源代码和文档。不含目标标题的文件、可执行程序、密钥、纹理、着色器、截图或二进制转储。`.gitignore` 与 `cargo xtask policy` 强制保障（见 [asset-policy.md](asset-policy.md)）。用户自行提供合法获取的主机版本并保存在仓库外。非官方粉丝研究项目，与主机厂商或标题发行方无关联。

---

## 🎯 它做什么

把为主机制作的可执行程序当作原生 x86-64 代码在 Windows 上运行。运行时实现标题使用的主机系统接口，将图形命令与着色器转换至宿主 D3D12，解码压缩纹理与音频格式，并将派生数据写入仓库外的缓存。

| 🏷️ 特性 | 📝 说明 |
|---|---|
| **零资产** | 仓库内无受版权保护文件；一切由用户自己的文件生成 |
| **分层设计** | 平台代码与标题专用代码分离；多数 crate 可用任意主机标题测试 |
| **安全默认值** | 实验性改进均为 opt-in；无硬件类别证据就不改默认值 |
| **可验证关卡** | 构建、单元测试、translate 计数、资产策略与长时间实机运行统一记录 |
| **单一前端** | `victory` 命令行；无需外部启动器或安装程序 |

---

## 🏗️ 架构

```text
用户文件（始终在仓库之外）      兼容层
─────────────────────────────   ──────────────────────────────────────────
标题文件 ─────────────────────► victory-pipeline + victory-game
                               (victory-formats, victory-shader)
                                          │
                                          ▼
                               cache_dir: 已转换的数据
                                          │
标题程序 ──► victory-loader ───► 标题代码（原生 x86-64）
             准备、映射、绑定      │ 导入
                                          ▼
                               victory-hle ── 宿主 Windows API
                                          │ D3D12.X
                                          ▼
                               victory-gpu ──► 宿主 D3D12
                                          │ 创建管线时转换着色器
                                          ▼
                               victory-shader ◄─► cache_dir
```

> 💡 着色器在**创建管线时**转换，与字节来源（可执行程序、归档、内存）无关。预热只填充缓存，不保证正确性。

| 📦 Crate | 🛠️ 职责 |
|---|---|
| `victory-core` | 配置、仓库外路径强制检查、日志 |
| `victory-pe` | 只读 PE32+ 与导入库分析 |
| `victory-loader` | 映像准备、映射、绑定、TLS、崩溃报告 |
| `victory-hle` | 主机 API 实现、宿主传递策略、虚拟驱动器 |
| `victory-gpu` | D3D12.X 对象、命令列表与 GPU 内存 → 宿主 D3D12 |
| `victory-shader` | 主机着色器容器 → 宿主着色器；结构化与验证 |
| `victory-formats` | 纹理布局、去平铺、BCPack、音频编解码器 |
| `victory-pipeline` | 转换器接口、内容寻址缓存 |
| `victory-game` | 标题专用格式、构建标识、钩子 |
| `apps/victory` | 命令行前端（`run`、`census`、`translate`、`replay` 等） |
| `xtask` | 资产策略检查、git 钩子安装 |

📄 详见：[architecture.md](architecture.md)。

---

## ⚙️ 安装与构建

### ✅ 前置条件

- Windows 10/11 x64、AVX2 CPU、支持 Shader Model 6.6 与 mesh shader 的 D3D12 GPU
- Rust 工具链（由 `rust-toolchain.toml` 固定）+ MSVC C++ Build Tools 与 Windows SDK
- 建议 64 GB 系统内存；测试配置为 16 GB VRAM 级别显卡

### 🔨 构建

```powershell
git clone https://github.com/lepotane/VIctory-leonida.git
cd VIctory-leonida
cargo build --release --locked -p victory
cargo xtask install-hooks        # pre-commit: cargo xtask policy --staged
```

> ⏳ 首次构建耗时较长，主要为 CPU 与着色器工作。`cargo xtask policy` 按白名单检查文件：记录的关卡结果为 **305 个文件、0 项违规**。

### 🚀 配置与启动

```powershell
copy victory.example.toml victory.toml   # 被 git 忽略
# 将 victory.toml 中的 game_dir 指向你自己的、仓库之外的文件
$env:VICTORY_GAME_DIR = 'D:\my-own-files\build'
.\scripts\windows\play-rtx-1080p.ps1
```

> 🔒 `victory.toml` 与环境变量只保存你自己的路径；都不会进入仓库。派生数据位于 `cache_dir`，且在仓库外。`scripts/windows/` 辅助脚本负责配置、预热与帧生成；本仓库不含可下载安装包或启动器。

---

## 🎮 控制、菜单与帧节奏

| ⌨️ 控制 | 🧾 作用 |
|---|---|
| **F1** | 设置菜单（DLSS、帧生成、帧率上限、HDR、鼠标与键盘） |
| **F3** | 统计面板：FPS/ms、生成的帧、GPU/submit/copy-back 耗时、RAM/VRAM |
| **Alt+R** | NVIDIA 覆盖层，显示真实输出 FPS |
| **鼠标与键盘** | 可选配置（`VICTORY_MNK`），默认关闭 |

> 🎛️ F1 菜单保存到 `%LOCALAPPDATA%\victory\victory-settings.txt`，每次启动时叠加在游玩设置之上。默认值：DLSS `quality`，帧生成 `0` (OFF)；`auto` 帧生成类型在 RTX 40+ 上选择 DLSS FG，否则选择 FSR 3 (2X)。NVIDIA/AMD 运行时文件由各自供应商提供，仓库中不含（`victory get-dlss`、`victory get-fsr`）。Smooth Motion 是驱动级 NVIDIA 选项：与帧生成同时开启时、以及基础 FPS 低于约 18-20 时，应保持关闭。详情：[docs/CONTROLS.md](CONTROLS.md)。

---

## ✅ 验证关卡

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

| 🔬 关卡 | 📈 最近记录状态 |
|---|---|
| `translate --validate`（W32） | 程序 `26177/26177`、VS/PS `14259/14259`、CS `2763/2763`、MS `8694/8765` |
| `translate --validate`（W64） | CS `2761/2763`（两个已知 TGSM 限制）、MS `8694/8765` |
| `translate --linked` | 超大的 **71/71** 个 mesh 程序与像素着色器链接后，均在 32768 字节内有效 |
| DXR 状态 | `DXR-STATE 86 trace / 52 lifted / 8 pre-shrink / 34 software`；默认未开启 |
| `translate --validate`（开启 `VICTORY_PORT_CBV=1`） | 与 W32 相同的计数（`26177/26177`、CS `2763/2763`）；无着色器回归 |
| `translate --validate`（开启 `VICTORY_PORT_RT=1`） | 关闭时旧路径不变；可选提交路径不改变着色器表 |
| 单元测试（最近一轮） | shader `367/0`、gpu `523/0`、hle `183/0` |
| 资产策略 | `313 files ok`、`policy=0` |
| `translate --validate` 用时（预热，配对） | 基线 `67.9 s` -> 第 13C-1 波 `63.3 s` |
| 实机关卡 | 10/10，均为 `EXITCODE=0` |

> 📐 **测量定义：** 独立的 `translate --validate` 计数按设计保持 `8694/8765`；这 71 个程序只有与像素着色器链接后才有效。臆造配对属于推测行为，故未进行。见 [VALIDATION.md](VALIDATION.md)。

---

## 🎚️ Opt-in 开关原则

一项新优化只有在相同硬件、相同场景窗口的交替 A/B 运行中，让中位数与 p99 都获得一致改善且不引入其他回退时，才会成为默认值。缺乏中位数证据、只改善 p99、或未在另一类硬件上验证的改动，一律保留为 `VICTORY_*` opt-in。无法识别硬件类别时选择保守路径；本轮未测 8 GB VRAM 与 AMD 路径，因此默认值未改。

🟢 `VICTORY_TEXTURE_MAX_SIZE` · 🟢 `VICTORY_BVH_INPUT_SKIP` · 🟢 `VICTORY_ASK_RESERVATION` · 🟢 `VICTORY_BURY_ASIDE` · 🟢 `VICTORY_LAND_ASIDE` · 🟢 `VICTORY_PORT_GUARD` · 🟢 `VICTORY_PORT_JOURNAL` · 🟢 `VICTORY_TEXTURE_ROOM_EXACT` · 🟢 `VICTORY_ARENA_LINE` · 🟢 `VICTORY_ARENA_BUDGET` · 🟢 `VICTORY_PRESSURE_CARD_PERCENT` · 🟢 `VICTORY_ALIAS_RT` · 🟢 `VICTORY_READBACK_POOL` · 🟢 `VICTORY_BAR_SMART_MB` · 🟢 `VICTORY_PORT_CBV` · 🟢 `VICTORY_PORT_RT` · 🔴 `VICTORY_DXR`（默认关闭）

📄 完整列表、默认值与依据：[SWITCHES.md](SWITCHES.md)。

---

## 📊 性能：方法与真实结果

**测试机：** Ryzen 9 9950X3D + GeForce RTX 4060 Ti 16 GB（驱动 `621.40`）+ 64 GB 内存，Windows 11 x64。
**配置：** Series-S、1920×1080 SDR、`victory-submit` 固定在物理核心。
**方法：** 录制输入，每次至少 120 秒（soak 300 秒以上），按 `draws/frame` 阈值分离世界场景窗口；同一会话报告中位数 FPS、中位帧时、p99 与累计计数器。

> ⚠️ 会话在不同日期、不同场景/缓存/温度窗口中进行。下表为**独立观测，而非累计增益**。

| 🕒 会话 | ⏱️ 时长 / 游玩 | 🎯 中位 FPS | ⏱️ 中位 ms | 📉 p99 ms | 📝 备注 |
|---|---|---:|---:|---:|---|
| 基线 1080p (`v0.1.0`) | 8/15 个样本 | `16.5 → 19.4` | `65.1 → 58.4` | — | 同一会话前后；GPU `9.1 → 6.4 ms` |
| 第 6 轮 | `211.9 s` | `15.7`（稳定段 `~20.2`） | `65.3` | `6658.6` | p99 来自一次加载尖峰 |
| 第 8 轮纹理上限（opt-in） | `211.8 s` | `11.4 → 12.9` | `88.7 → 77.5` | `1914.2 → 373.4` | 未直接证明节省 VRAM |
| 第 9 轮转换器正确性 | `211.3 / 211.4 s` | `16.6 → 14.8` | `60.2 → 67.8` | `677.1 → 644.1` | 热缓存 + 场景偏移；无系统性回归 |
| 第 10 轮（SDR / DXR+`NO_SLAB`） | `211.9 s` | `11.3` / `19.4` | `88.9` / `53.1` | `731.8` / `178.4` | 默认 DXR 在 57.2 秒失败 → **NO-GO** |
| 第 11S.2b 轮（71 组链接） | `145.6 s × 2` | `21.0 → 20.9` | `48.1 → 47.8` | `2256.8 → 209.4` | 噪声范围；p99 取决于加载时刻 |
| 第 11S.4 轮（`BURY_ASIDE`，opt-in） | `~212 s × 4` | `11.4 / 11.8 → 19.4` | — | — | 一致增益；未跑完整 DXR 矩阵 |
| 第 11S.5 轮（`LAND_ASIDE`，opt-in） | `~213 s × 4` | `15.3 → 16.0` | `65.2 → 62.6` | `915.6`（开启） | 噪声范围；未默认开启 |
| **第 12 轮主 soak** | `361.8 s` / **312 s 游玩** | **`15.3`** | **`65.5`** | **`745.8`** | RAM WS `32.64 GB`、commit `41.46 GB`；0 错误 |
| 第 13A 轮重复基线（A2） | `180 s` | `18.2` | `55.2` | `392.2` | library 使 p99 达 `130.7 ms`；中位数有代价 |
| 第 13B 轮修正基线 | `186.3 s` / `128 s` | `13.0` | `77.8` | `1316.0` | 开启 `BURY_ASIDE`+`LAND_ASIDE` 后 p99 `276.3 ms` |
| 第 13B 轮模拟 8 GB | `121.3 s` / `72 s` | `20.5` | `48.9` | `200.5` | **任务窗口不同**，不可比较 |
| **第 13B-2 轮**（`ALIAS_RT` / `READBACK_POOL`，opt-in） | `~187 s` / `135-141 s` | `19.4 → 19.6 / 19.4` | `51.5 → 51.0 / 51.6` | `1318.6 → 279.0 / 381.2` | A → B（alias）/ C（alias+池+aside）；300 个 aliased RT / 节省 388 MB、5707 次 readback 复用；0 错误 |
| **第 13B-3 轮**（`BAR_SMART_MB` / `PORT_CBV`，opt-in） | `~187 s` / `135-141 s` | `20.1 → 20.0 / 19.3 / 20.1` | `49.7 → 50.0 / 51.7 / 50.2` | `1523.6 → 318.0 / 338.3 / 477.9` | A → B（ReBAR）/ C（port 5）/ D（stacked）；该场景未触发热度迁移与就地 CBV，无可证实收益；0 错误 |
| 第 13B-3 轮重复基线（A2） | `186.4 s` / `138 s` | `18.5` | `55.7` | `931.0` | 同一二进制、开关关闭；`18.5-20.1 FPS` 的基线波动使 B/C 差异处于噪声范围内 |
| **第 13B-4 轮**（`PORT_RT` 可选、通用防护默认开启） | `~187 s` / `127-137 s` | `15.2 → 17.1 / 16.7 / 19.7` | `71.8 → 58.6 / 61.0 / 50.7` | `1020.2 → 291.3 / 176.6 / 169.8` | A → B（Port RT）/ C（`PORT_CONSTANTS`+`PORT_CBV`）/ D（叠加）；Port RT 计数 `0.00`、CBV 就地表 `0`，无可证实收益；防护正常，0 错误 |

> 💾 **VRAM 说明：** 日志中的 `78,786 MB`、`107,776 MB` 是累计上传计数器，非瞬时 VRAM 占用。预算 `15339 MB`，16 GB 卡瞬时峰值 `15280 MB`。注意事项见 [VALIDATION.md](VALIDATION.md)。

---

## ⚠️ 已知限制

- 🔴 默认 DXR 为 **NO-GO**：无论是否使用 `NO_SLAB`，`56.7 s` / `~57 s` 会话中均重现 `0x887A0006`；根因为 slab 生命周期。
- 🟠 昏暗与低光照场景仍会压暗阴影；色调映射/曝光调整仍在进行。
- 🟠 Wave64 `CS 2761/2763`（两个 TGSM 限制）与独立 MS `8694/8765` 是已知计数；71 个程序仅在链接后有效。
- 🟠 加载期间 p99 可能很高（soak 为 `745.8 ms`，13B 基线为 `1316 ms`）。
- 🟡 8 GB VRAM 与 AMD 路径未验证；相关开关保持关闭。
- 🟡 13B-3 的 opt-in 未设为默认：`VICTORY_BAR_SMART_MB=512` 在测量窗口内为中性，`VICTORY_PORT_CBV=1` 有轻微中位数代价；该场景未触发热度驱动迁移和就地 CBV 路径。
- 🟡 13B-4 的 `VICTORY_PORT_RT=1` 有激活日志但计数全为 `0.00`；保持可选且关闭。`PORT_CONSTANTS=1` 下 port 1 就地工作（185 MB），`PORT_CBV` 仍报告 `0` 个就地表。防护是默认安全保护，不是性能承诺。
- 🟡 静态关卡干净，但 `clippy` 基线为 `63` 条源码警告（无新增）。

📄 详情：[KNOWN-LIMITS.md](KNOWN-LIMITS.md)。

---

## 📚 文档

| 📄 文档 | 🧾 内容 |
|---|---|
| [architecture.md](architecture.md) | 分层、导入解析、着色器管线、缓存 |
| [CONTROLS.md](CONTROLS.md) | F1 菜单、F3 面板、DLSS/FSR 3、Smooth Motion、鼠标与键盘 |
| [VALIDATION.md](VALIDATION.md) | 关卡、测量方法、逐轮原始结果 |
| [SWITCHES.md](SWITCHES.md) | opt-in 开关、默认值、硬件决策 |
| [KNOWN-LIMITS.md](KNOWN-LIMITS.md) | 开放风险与 NO-GO 决策 |
| [asset-policy.md](asset-policy.md) | 零资产规则与唯一有文档记录的例外 |
| [LEGAL.md](../LEGAL.md) | 互操作性声明、署名、免责声明 |

🔤 本 README 的翻译：[🇬🇧 English](../README.md) · [🇹🇷 Türkçe](README.tr.md) · [🇷🇺 Русский](README.ru.md)。

---

## 🙏 鸣谢

本分支吸收了其他清理实现项目的代码与思路。凡适配代码，提交都保留 `Based-on:` 行，完整记录在 [LEGAL.md](../LEGAL.md) 第 7 节。以下只是简要汇总，并非对他人作品另行授权。

**已适配到本分支的代码**

- `trustno1-coder/VIctory-NVIDIA`（`git.gtahub.st` 镜像）- 计算管线等待上限、标量 min/max 比较、纹理空间与 arena 预算、瞬时 RT 别名、管线库批量写入。
- `DoubleGhosty/cool_fox` - 图像查询范围、主机波次重新转换、渲染 port 6 与 7、回读缓冲池、小资源探测、渲染 port 5 常量缓冲读取。
- `ZigZagBoi1/ScarlettPort` - BVH 输入跳过、写监视预留、退役/落位旁路、超过 32 KiB 的 mesh-pixel 链接。
- `Fayberr/Victory-United` - 可选启用的纹理尺寸上限。
- `Itsbatt-victory-unified` - port 7 日志工作的一部分。
- `flamingo` - 管线库批量写入与非阻塞保存。
- `brothernog-rota` - 基于代价的智能 ReBAR 窗口放置。
- `mavis140-mavis-9070xt` - 显卡压力空闲门控。

**仅作参考（参考思路，未复制代码）**

`Marvisak/VIctory` · `maren-halv/VIctory-DXR` · `avatarmanz/VIctory-7900XTX` · `Belobug/VIctory-Belobug-AMD` · `realblastex/flamingo` · `LoverCatys/ruff-lab` · `uiliannn/VItoriaBr` · `codec-d/cool_fox` · `voidopcode/vilocity` · `crossducking/RAZDA4A-XEN` · `4lwayz/portwatch-vi`（提交渠道）· `proneonn-Vertex`（并行写监视询问曾在此尝试并回退；Zen 指令模拟此前已存在）。

**未随仓库提供的运行时组件**

NVIDIA Streamline / DLSS / 帧生成与 AMD FSR 3 文件由用户在运行时从自备目录加载，不在本仓库中。Microsoft D3D12 运行时同样按需另行获取。

---

## 🧾 许可与来源

GNU General Public License v3.0 或更高版本（[LICENSE](../LICENSE)）；更多信息见 [LEGAL.md](../LEGAL.md)。代码与思路背后的项目和人员已列于上方鸣谢一节；逐提交的完整记录保留在 `LEGAL.md` 与 `Based-on:` 行中。

> 🚫 非官方粉丝作品。与主机厂商或标题发行方无关联。不托管、不链接、不分发受版权保护的文件。
