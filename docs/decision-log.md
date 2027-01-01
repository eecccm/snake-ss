# 决策记录

## 2026-12-27 开工前确认（方案 §22.10）

| 编号 | 决策 | 结果 |
| --- | --- | --- |
| Q1 | Steam 联机定位 | B：桌面端优先 Steamworks 大厅/P2P，`peerlink` 备用并继续支持 Android/热点/局域网 |
| Q2 | Steam 首发平台 | A：仅 Windows 首发，macOS/Linux 后续 |
| Q3 | Steam 首期功能 | B：仅 Steam Cloud 云存档（录像/设置，不同步 `device_identity.json` 私钥） |
| Q4 | 名称与定价 | A + 买断 5 元：先用临时代号，正式名上架前确定 |
| Q6 | 源码托管 | C：Gitee 私有仓库（待提供仓库地址/账号准备情况，禁止发送密码或令牌） |
| Q7 | GUI 技术栈 | B：纯 Rust 原生 GUI（egui/wgpu 自绘），不安装 Node/Tauri |

## 2026-12-27 多商店发布范围扩展（方案 §23）

- 发布渠道扩展为 Steam、Microsoft Store、TapTap。
- Steam：Windows 首发；买断 5 元；Steamworks 大厅/P2P + `peerlink` 备用；首期仅 Steam Cloud。
- Microsoft Store：与 Steam 共用 Windows 桌面构建，优先 MSIX；账号类型（个人/公司）与定价待确认。
- TapTap：Android APK；中国大陆正式上线/内购需版号，无版号只能试玩/预约展示；需 ICP/App 备案、防沉迷、隐私合规、软著等；上线路线与主体待确认。
- 待确认：T1 Microsoft 账号类型、T2 Microsoft 定价、T3 TapTap 路线、T4 TapTap 主体、T5 首发顺序、T6 正式名称与 Android 包名。

## 2026-12-27 多商店确认结果（方案 §23.8）

| 编号 | 决策 | 结果 |
| --- | --- | --- |
| T1 | Microsoft Store 账号类型 | 个人 |
| T2 | 定价 | 全渠道免费（Steam 后续也免费）；默认不含内购；原买断 5 元方案取消 |
| T3 | TapTap 上线路线 | 申请版号正式上线 |
| T4 | TapTap 发布主体 | 个人（存在版号资质冲突：个人通常无法作为网络游戏版号申报/运营主体） |
| T5 | 首发顺序 | Microsoft Store 先发 → TapTap；Steam 暂不考虑 |
| T6 | 正式名称 | `snake-ss`（仓库目录/包名暂不改动） |

## 2026-12-27 TapTap 资质路径确认（方案 §23.9）

- 选择 B：坚持个人主体，TapTap 以免费试玩 / 预约形式发布。
- 不申请版号、不做正式上线、不开放内购；未来若正式上线需转企业运营主体或与持证出版/运营单位合作。
- 试玩合规按 TapTap 要求准备防沉迷、隐私合规、ICP/App 备案（无版号可用测试游戏备案辅助证明，仅限 TapTap 测试）。

## 2026-12-31 开源许可证与 Gitee 仓库

- 用户要求“所有衍生游戏必须开源”，项目采用 **GPL-3.0**（GNU General Public License v3.0）。
- 已在 Gitee 创建公开仓库：https://gitee.com/eecccm/snake-ss，初始化分支 main，包含 LICENSE（GPL-3.0）、.gitignore（Rust）、README。
- 本地仓库补充 LICENSE 与 README 许可证说明；后续发布前须完成依赖/素材/SDK 的 GPL-3.0 兼容性审计。

## 2026-12-31 P1 单机垂直切片实现口径

- **范围**：只实现离线人机练习（本地单机）与配套 GUI、AI、录像/回放；不实现联机房间/协议/中继，不接入任何商店 SDK，不发起网络请求。
- **GUI**：`eframe = 0.31.1` + `egui = 0.31.1`，启用 `wgpu` 渲染器，默认特性关闭（仅 `wgpu`、`default_fonts`）；运行时加载系统 CJK 字体（Windows 优先 `msyh.ttc` / `simhei.ttf`）。Windows/macOS/Linux 桌面端共用 crate `snake-gui` 与统一入口 `snake-gui::entry::run`。
- **核心规则歧义选择（已写入 `snake-core` 代码与测试）**：
  - 死亡尸体格取“死亡判定时移动前的原占据格”，保证原地撞墙的长度 3 蛇也留下 3 格尸体；尸体仍 50/50 在下一 tick 生效，长度关系 `len == score + 3` 保持。
  - 撞他人身体采用“每轮同时判定所有碰撞者并移除、重复至无新增”的批次不动点处理，而非最大不动点。
  - 预留格判定只认 `pending_corpse.effective_frame > 当前 frame`（当 tick 即将生效的不再算预留）。
- **AI**：
  - 三档策略：简单 = 较高失误率（45% 随机合法方向，其余在立即安全方向中随机）；普通 = 立即安全 + BFS 到最近普通食物的最短路径（同距随机）；困难 = 立即安全 + 可达空间最大化 + 食物距离 + 避让对手蛇头/对手下一步 + 对手可达空间压制 + 死胡同惩罚。
  - 只读取 `GameView` 公开盘面；随机种子由公开盘面的确定性哈希派生（不读 `frame_seed`/未来流），保证固定局面可复现。
  - 立即安全判定包含：撞墙、固定障碍、下一 tick 生效的尸体障碍格、自身新身体、同 tick 对手蛇头同格、对手“保持当前方向直行”的预测身体（对手下一步必死时按规则释放其身体）。
  - 策略版本号：`snake-ai/1`。
- **本地存储**：默认 `%APPDATA%\snake-ss`（Windows）/ `~/.local/share/snake-ss`（Linux）/ 可用 `SNAKE_SS_DATA_DIR` 覆盖；`settings.json` + `replays/replay-*.json`；设置文件损坏时自动备份为 `settings.json.bak` 并恢复默认。
- **离线练习录像**：复用 `snake-core::ReplayFile`（schema `snake-ss-p1/replay-1`，`mode=offline_practice`）；仅在 `auto_save && save_offline_practice` 时自动保存；回放前先 `verify()` 完整重算比对，再通过 `feed_recorded_inputs` 逐帧推进或 `rebuild_until` 重建。
- **主题**：默认 `system`；`game` 主题仅改页面背景/卡片/边框/按钮装饰，棋盘背景/网格/蛇/食物/障碍使用固定高对比配色；系统深浅色变化时弹窗询问“立即切换/保持当前”。
- **设置项**：保留 `save_player_match` / `save_spectator_view` 字段与开关占位（联机 P2 开放后才生效），当前仅 `save_offline_practice` 实际写入本地录像。

## 2026-12-31 P2 起步：snake-net 房间基础层口径

- **范围**：只落地纯离线规则/身份/大厅状态机与单元测试，不涉及网络 IO、传输层与任何商店 SDK。
- **规则工具**：PSK 6–32 位 ASCII 0x21–0x7E；6 位码字符集 58 个（大写去掉 I/O，小写全保留，数字 2–9），`generate_code_pair` 使用调用方熵 + SHA-256 拒绝采样，保证房间码与观战码不同；昵称/房间名先 trim 再按白名单校验（ASCII 0x21–0x7E、CJK 基本区+扩展 A、20 个固定中文标点），禁止内部空白、emoji、控制/零宽字符；昵称禁 `#\d+$` 结尾；聊天换行（含 CRLF）转一个半角空格、删除控制字符、trim 后按 Unicode 码点 ≤200。
- **设备身份**：`device_id_hex` 使用 SHA-256("snake-device-v1" ‖ u32be(ed_len) ‖ ed_pub ‖ u32be(sm2_len) ‖ sm2_pub) 小写 hex；PoP 原文 `snake-pop-v1 ‖ nonce(原始32字节) ‖ role`；绑定原文 `snake-bind-v1 ‖ device_id(hex ASCII) ‖ ed25519_pub ‖ sm2_pub`；TOFU 先查公钥→device 冲突（`device_binding_mismatch`），再查 device→公钥冲突（需交叉签名 `binding_proof`）；签名/验签实现待后续接入成熟库。
- **大厅状态机**：时间由调用方传毫秒；成员变化事件在前、倒计时取消/重排事件在后；玩家/观众重名自动追加 `#2`、`#3`…；AI 名称采用协议格式 `AI-easy-1` / `AI-normal-1` / `AI-hard-1`，按难度独立最小可用序号；系列赛内移除/改难度把旧 AI 记入 `withdrawn_ai`（保留原 pid、join_seq、难度、序号），再次添加同难度同序号恢复原 pid，新系列赛清理记录。
- **门禁与倒计时**：R158 在线可操作真人数 + 在座 AI ≥2 且至少 1 真人；R159 除房主外全部持有玩家席位的人类（含离线、保留、withdrawn）必须在线且 ready；仅房主+AI 即使开启 auto_start 也不自动倒数；3 秒倒计时取消原因覆盖 member_joined / member_switched / ai_roster_changed / roster_changed（就绪变化/退出）/ player_disconnected / spectator_changed / seat_released / host_cancelled 等，取消后立即按新名单重算，满足条件则重新 3 秒倒数。
- **强制释放保留席位（等待大厅）**：仅离线/保留/withdrawn 的非房主席位；释放后只剩房主则拒绝（would_leave_only_host）；同设备有活跃观众未勾选 ack 返回 same_device_ack_required；释放后成员列表移除、积分榜写入 `force_released` 摘要、不拉黑；同设备观众会话保留。

## 2026-12-31 P2 续：握手与防暴力限流口径

- **范围**：`snake-net` 新增 `guards` 与 `handshake` 两个纯离线模块；具体签名算法（Ed25519/SM2）与 PSK 确认值派生（Argon2id / SM3-HKDF）不在此层内置，通过 `CryptoVerifier` 与 `psk_verify` 回调由上层注入，单元测试使用假验签器。
- **握手顺序**：版本门禁（proto=3 且 client_ver≥6.4.0）→ 挑战未过期（30 秒，到点即过期）→ 双公钥/当前套件公钥/`device_id` 绑定校验 → PoP（`snake-pop-v1‖nonce‖role`）→ TOFU/交叉签名 → 设备 PSK 冷却 → 单连接 PSK 退避/关闭状态 → PSK 确认值校验 → 认证成功清零设备累计。
- **错误语义**：版本不符 `version_mismatch` 关闭；挑战过期、双公钥缺失/不匹配、PoP 失败统一 `pop_invalid` 关闭，仅使同 IP 连续 `pop_invalid` +1，不进入 PSK、不计 PSK 失败；TOFU 冲突分别 `device_binding_mismatch` / `binding_proof_required` / `binding_proof_invalid`，均关闭；PSK 失败前 4 次 `bad_psk(retry_after_ms)` 不关闭（退避期内重试不再计失败），第 5 次 `bad_psk` 关闭并同时触发设备级累计；设备冷却 `psk_rate_limited(retry_after_ms)` 关闭且不调用 PSK 校验。
- **TOFU 集合**：交叉签名验证通过后把两套套件公钥都记入该 `device_id` 的可信集合，之后在 Ed25519 与 SM2 房间之间来回切换无需重复 `binding_proof`；同公钥绑定不同 `device_id` 始终拒绝。
- **设备级 PSK**：周期起点为周期内首次失败时刻；每满 5 次（5/10/…）冷却档位 60→120→240→480→900 秒封顶；周期到期（`now >= cycle_start + 24h`）立即删除条目（清空累计、档位与剩余冷却），下次失败重新起算周期；认证成功删除条目。
- **IP 防洪**：新建连接固定 10 秒全局窗口（`now / 10000`），窗口滚动时统一清零每 IP 新建计数；每 IP 每窗口最多接受 60 条新连接、同时未认证最多 32 条；超出返回 `connection_rate_limited(retry_after_ms)`，`retry_after_ms` 取到窗口边界剩余时间并钳制 1~5 秒；被拒尝试不占计数；`pop_invalid` 连续计数不按时间窗，满 10 次清零计数并触发 5 秒冷却，任一成功 PoP 或认证清零连续计数，冷却只作用于新连接、不拉黑设备/不计 PSK。

## 2026-12-31 P2 续：真实密码学实现口径

- **范围**：`snake-net` 新增 `crypto` 模块，补齐 Ed25519/SM2 双设备身份、真实签名验签与 PSK 确认值派生；身份密钥落盘（`identity-ed25519.key` / `identity-sm2.key`）与传输层留待后续。
- **依赖与许可证**：`ed25519-dalek 2.2.0`（BSD-3-Clause）、`sm2 0.14.0`（Apache-2.0 OR MIT）、`sm3 0.5.0`（MIT OR Apache-2.0）、`argon2 0.5.3`（MIT OR Apache-2.0）、`hkdf 0.13.0`（MIT OR Apache-2.0）、`subtle 2.6.1`（BSD-3-Clause）、`getrandom 0.3.4`（MIT OR Apache-2.0）；传递依赖全部为 MIT/Apache-2.0/BSD 系宽松许可，GPL-3.0 兼容审计通过，记录见 `third_party/licenses/snake-net-crypto-audit.md`。注意 `hkdf` 必须用 0.13（digest 0.11）以匹配 `sm3 0.5`，`hkdf 0.12` 与 `sm3 0.5` 摘要代际不同不可组合。
- **设备密钥**：`DeviceIdentity::generate()` 用 `getrandom` 取 32 字节种子构造 Ed25519 私钥，SM2 私钥由 RustCrypto `SecretKey::generate()` 生成；导出为两个 32 字节私钥 hex（可恢复且公钥/`device_id` 不变）；Ed25519 公钥 32 字节、SM2 公钥为未压缩 SEC1 65 字节（`0x04` 开头）。
- **签名**：Ed25519 64 字节签名使用 `verify_strict` 严格校验；SM2 使用 GM/T 0003 默认 DistID `"1234567812345678"`（`SM2_DIST_ID`）与 64 字节 `r‖s` 签名；PoP 与 `binding_proof` 复用 `device.rs` 既定载荷，不改变线协议字段。
- **PSK 确认值**：`context = SHA-256("snake-psk-context-v1" ‖ 0 ‖ algo ‖ 0 ‖ role ‖ 0 ‖ nonce(32B) ‖ 0 ‖ device_id_hex)`；标准套件 `Argon2id(psk, salt=context)`（Argon2 v19、m=19456 KiB、t=2、p=1，输出 32B）；国密套件 `HKDF-SM3(salt=context, ikm=psk, info="snake-psk-sm3-v1")` 输出 32B；`hello.psk_proof` 传 64 位小写 hex（校验接受大小写）；比较使用 `subtle::ConstantTimeEq` 恒定时间；口令本身不上线。该公式为项目内部协议，客户端/主机需使用同一实现，后续跨端（Android/Web 本地试玩不连正式主机）需按此互通。
- **握手接入**：`RealCryptoVerifier` 可直接传给 `Handshake::handle_hello`；PSK 回调可直接使用 `verify_hello_psk_proof(psk, algo, nonce, hello)`；握手状态机/限流顺序与既有错误语义不变。
- **验证**：`cargo test -p snake-net` 共 41 个测试通过（新增 6 个，覆盖双套件签验签/篡改拒绝、私钥 hex 往返、PSK 绑定域、双套件真实握手、错误口令与伪 PoP、跨套件 TOFU 交叉签名）。

## 2026-12-31 P2 续：设备身份文件落盘口径

- **文件格式**：`identity-ed25519.key` 与 `identity-sm2.key` 各存 64 位小写十六进制私钥 + 换行；`device_identity.json` 存 `schema="snake-device-identity/1"`、`device_id`、`ed25519_pub`、`sm2_pub`、`ed25519_fp`、`sm2_fp`，不含任何私钥。`ed25519_fp`/`sm2_fp` 复用 `pubkey_fingerprint`（SHA-256 前 16 字节小写 hex）。
- **加载/创建策略（`load_or_create_identity(dir)`）**：目录不存在时创建并设权限；两个私钥都不存在且无记录 → 生成新身份并落盘；只有任意一个私钥 → `PartialIdentity{missing}`；只有记录没有私钥 → `RecordWithoutKeys`（后两者绝不自动生成覆盖旧身份，避免 `device_id` 变化导致拉黑/rejoin 绑定失效）；两私钥有效时校验记录，记录缺失或 JSON 损坏 → 按私钥重建记录并置 `record_rebuilt=true`，记录可解析但字段不匹配 → `RecordMismatch{field}` 且不覆盖现场；私钥格式无效 → `InvalidKeyFile{file}`。
- **原子性与权限**：写入使用同目录临时文件（`create_new`）+ `sync_all` + `rename`；Unix 下密钥文件 `0600`、新建目录 `0700`；Windows 依赖用户目录 ACL；Android 后续改用 Keystore（不直接落明文文件）。首次落盘中途失败会删除本次已写文件，避免半套身份。
- **依赖变化**：`serde_json` 从 `snake-net` 的 dev-dependency 调整为普通依赖（workspace 既有依赖，许可证 MIT OR Apache-2.0，无新增第三方包）。
- **验证**：`cargo test -p snake-net` 48 个通过（新增 7 个：首次生成/重载、缺少 SM2/Ed25519 各自拒绝重建、记录缺失/损坏重建、只有记录拒绝、非法私钥拒绝、记录不一致拒绝、Unix 权限 `0600/0700`）。

## 2026-12-31 P2 续：邀请票据与短串口径

- **范围**：`snake-net` 新增 `invite` 模块（纯离线，时间与熵由调用方注入），不涉及网络 IO 与传输层。
- **签名票据**：`InvitePayload { schema="snake-invite/1", ticket_id(32 hex), role, code6, expires_at_ms }`；签名原文 `snake-invite-v1\0schema\0ticket_id\0role\0code6\0expires_at_ms(8B 大端)`；`SignedInviteTicket` 携带 `sig_algo`、`signer_pubkey`（主机当前套件公钥 hex）与 `signature`（hex）；标准套件 Ed25519、国密套件 SM2；验签先查 schema/码/`ticket_id` 格式/套件/主机公钥是否一致再验签。
- **账本与消耗**：`InviteBook` 以短票据和 `ticket_id` 双索引保存已签发票据；`check` 只校验不消耗（角色、码、签名、是否已用、是否过期），在口令/席位等全部通过并真正发出 `welcome` 后才调用 `consume`；玩家票据（`role=player`）首次 `consume` 后标记已用，之后返回 `invite_used`；观战票据（`role=spectator`）有效期内可重复 `consume`；`now_ms >= expires_at_ms` 即过期；房间销毁时丢弃 `InviteBook` 即全部失效。
- **TTL 与码**：`invite_ticket_ttl_sec` 60~3600 秒、默认 600 秒；`code6` 必须通过 `validate_code`（6 位、排除 `0/O/1/I`、区分大小写）；房间创建后不可改/重置。
- **手动短串**：`SNK-S <P|S> <6位码> <短票据> <房间口令>`（单空格输出；解析允许多余空白、要求恰好 5 段）；短票据格式 6~8 位 ASCII 字母数字，生成时固定 8 位并从 `CODE_ALPHABET`（58 字符）拒绝采样；口令必须通过 `validate_psk`；含口令的 `ShortInvite`/`IssuedInvite` 的 `Debug` 输出以 `<redacted>` 隐藏口令。
- **令牌与一键链接**：`hello.invite_ticket` 可传短票据（6~8 位）或完整签名令牌 `snkt1:<hex(serde_json(SignedInviteTicket))>`；一键链接 `snake-ss://invite?ticket=<令牌>&code=<6位码>&role=<P|S>`，解析时校验角色/码并与票据载荷交叉核对、忽略未知查询参数（预留 `pw_enc`）。**当前链接不携带口令密文**，打开后仍需手动输入口令；等房间临时票据密钥接入后再补 `pw_enc`，本轮不虚构加密口令字段。
- **错误语义**：`InvalidTtl`、`TimeOverflow`、`InvalidCode`、`InvalidPsk`、`InvalidShortTicket`、`InvalidShortString`、`InvalidToken`、`InvalidLink`、`InvalidSignature`、`SchemaMismatch`、`RoleMismatch`、`CodeMismatch`、`Expired`、`Used`、`NotIssued`、`Crypto(CryptoError)`；口令/席位/可见性校验与票据校验的先后由上层入房流程决定，票据校验本身不消耗次数。
- **验证**：`cargo test -p snake-net` 54 个通过（新增 6 个：双套件签验签与篡改拒绝、短串/链接往返、玩家一次性/观战可复用/过期边界、错误角色码公钥套件拒绝、TTL 与码/口令校验、畸形输入与未知链接参数）。

## 2026-12-31 P2 续：房间准入与邀请权限口径

- **范围**：`snake-net` 新增 `admission` 模块（依赖 `invite`，纯离线；时间/熵/主机身份由调用方注入），不涉及网络 IO、口令校验与 `hello`/`switch_role` 解析；口令校验仍由握手与上层完成。
- **创建时锁定配置**：`RoomAdmissionConfig { visibility(public/private/hidden), room_code, spectator_code, allow_member_invite, allow_hotspot_mixed, invite_ticket_ttl_sec }`；房间号/观战码均须通过 `validate_code` 且互不相同；TTL 60~3600 秒；`allow_hotspot_mixed && visibility==public` 直接构造失败 `MixedRoomCannotBePublic`（对应方案 v5.0 Q4 B）。
- **加入校验**：`verify_join` 只校验不消耗；隐藏房缺少 `invite_ref` 直接 `invite_required`；普通房无票据时须提供与角色对应的 6 位码（玩家=房间号，观众=观战码），否则 `invalid_code`（映射 `bad_code`）；仅公开房且非热点混合允许 `from_lobby_card=true` 省略 6 位码；携票据时若同时给了 `code6` 必须与角色对应码一致，票据校验错误中 `Used`→`invite_used`，其余（角色/码不匹配、过期、伪造、非本房、短票据格式等）统一→`invite_required`；链接省略 6 位码时由票据补全返回实际 `code6`。
- **消耗时机**：`verify_join` / `verify_switch_to_player` 返回 `InviteClaim` 但不消耗；调用方在口令、席位等全部通过并成功发出 `welcome`/完成转职后调用 `commit_join` / `consume_claim`，保证口令错误等失败尝试不消耗票据；玩家票据一次性，观战票据可复用（`InviteBook::consume` 只复核有效期）。
- **邀请权限矩阵**：非在房成员一律 `invite_not_permitted`；对局中 `player` 邀请一律不签发（房主也不行），`spectator` 邀请仅房主；非对局中隐藏房仅房主；私人/公开房房主始终可邀请，其他成员仅在 `allow_member_invite=true` 时可邀请。权限通过后才检查频控；每名非房主成员（按 `member_key`，建议 `device_id` 或 pid/sid 稳定键）5 秒最多 1 次成功签发，频控期内返回 `InviteRateLimited{retry_after_ms}`；房主（`requester.is_host=true`）豁免频控，不检查也不写入 5 秒窗口（方案 §10.1 Q10 C）；权限/签发失败不占用额度，其他成员额度独立。
- **观众转玩家**：`verify_switch_to_player` 在隐藏房缺票 `invite_required`，有票按玩家一次性票据校验房间号；普通房无票返回 `Ok(None)`，若带票也校验并可在转职成功后消耗；票据已用返回 `invite_used`。席位/阶段/系列赛锁定/同设备玩家席位冲突仍由 `Lobby::switch_spectator_to_player` 负责。
- **错误映射**：`InvalidCode→BadCode`、`InviteUsed/InviteError::Used→InviteUsed`、`MixedRoomCannotBePublic→HiddenRootOnly`、其余准入/票据错误→`InviteRequired`；保留 `AdmissionError` 细分用于日志与测试。
- **验证**：`cargo test -p snake-net` 61 个通过（新增 7 个：配置校验、隐藏房玩家一次性与观战可复用、公开/私人码与大厅卡片/邀请、权限矩阵、5 秒频控失败不占额、隐藏房与普通房转职票据）。

## 2027-01-01 P2 续：房间会话层接入口径

- **范围**：`snake-net` 新增 `session` 模块（`RoomSession`），把 `admission`（可见性/票据/邀请权限）接入握手认证产物 `AuthenticatedIdentity` 与等待大厅 `Lobby` 的入房、观众转玩家、邀请签发；不解析 JSON、不做网络 IO、不验签 PoP、不校验 `psk_proof`。口令与 PoP 仍由 `Handshake::handle_hello` / 连接层在调用本模块之前完成。
- **`admit_hello(identity, from_lobby_card, now_ms)` 顺序**：
  1. 校验 `identity.sig_algo == 房间套件`，不符按 `pop_invalid`（异常防御）。
  2. 大厅预检：玩家在对局中 `game_in_progress`、系列赛锁定 `series_locked`、同设备已持任一真人玩家席位 `role_already_active`、玩家席满 `room_full`；观众在对局中且 `allow_midgame_spectate=false` 时 `spectate_disabled`、同设备已有观众 `role_already_active`、观战席满 `room_full`。重复角色检查先于容量检查。
  3. 调用 `RoomAdmission::verify_join(role, identity.code6, identity.invite_ticket, from_lobby_card, now_ms, sig_algo, host_pubkey_hex)`，错误按 `AdmissionError::to_join_reject_reason()` 映射（错码 `bad_code`、已用 `invite_used`、缺票/无效票 `invite_required`）。
  4. 全部预检通过后调用 `RoomAdmission::commit_join`；此时才消耗玩家一次性票据（观战票据仅复核有效期），对应方案“成功发出 `welcome` 后消耗”。失败尝试不消耗票据、不改大厅。
  5. 写入 `Lobby::join_human` / `join_spectator`（`device_id=Some(identity.device_id)`，昵称经大厅重名去重），返回 `JoinGrant { role, pid, sid, name, visibility, events }`（昵称取大厅去重后的结果）。
- **`switch_spectator_to_player(identity, invite_ticket, now_ms)` 顺序**：要求 `identity.role=Spectator` 且本房存在该 `device_id` 的观战席，否则 `role_not_spectator`；先检查同设备是否已持任一真人玩家席位（含保留/withdrawn，命中 `role_already_active` 且不退出观战席、不消耗票据）；再查 `phase=Lobby`（否则 `not_in_lobby`）、`series_locked`、玩家席是否已满；随后调用 `RoomAdmission::verify_switch_to_player`（隐藏房缺票 `invite_required`、已用 `invite_used`、其余无效票归 `invite_required`；普通房无票返回 `Ok(None)`，带票也会校验）。全部通过后先 `consume_claim` 再 `Lobby::switch_spectator_to_player(sid, now_ms)`，返回 `SwitchGrant { pid, name, visibility, events }`；`switch_role.psk_proof` 由连接层在调用前复核，本模块沿用已认证身份，不重做 PoP。
- **邀请签发**：`requester_for(identity)` 按 `device_id` 在 `Lobby.players`/`spectators` 中判定 `is_member` 与 `is_host`；`issue_invite(host_identity, requester, target_role, psk, now_ms)` 由 `Lobby.phase == Playing` 推导 `playing` 后调用 `RoomAdmission::issue_invite`（权限、5 秒频控、房主套件签名、对应角色码与配置 TTL）；`issue_invite_for` 为便捷入口。
- **当前边界**：`rejoin_token` 原席恢复尚未接入（当前同设备同角色仍在房按 `role_already_active` 拒绝，不顶替旧席）；`welcome`/`room_config` 消息体生成与 `switch_rejected` 枚举序列化未在本模块生成；传输层、对局内规则仍待后续。
- **验证**：`cargo test -p snake-net` 69 个通过（新增 8 个：公开/私人码与大厅卡片入房、隐藏房一次性票据与失败不消耗、隐藏房观战票据复用与转职票据缺失/已用、私人房无票转职、同设备玩家冲突先于票据检查且不消耗、阶段/系列赛/容量/重复角色门禁、权限矩阵与频控、关闭成员邀请仅房主可发）。

## 2027-01-01 P2 续：重连令牌 `rejoin_token` 与玩家原席恢复口径

- **范围**：`snake-net` 新增 `rejoin` 模块（`RejoinBook`），并在 `RoomSession::admit_hello` 接入玩家原席恢复；仍为纯离线内存账本，不解析 JSON、不做网络 IO、不改变 PoP/PSK 校验职责。
- **令牌格式与绑定**：`rj1:` + 64 位小写 hex（32 字节 `getrandom` CSPRNG，碰撞时重取）；`issue(RejoinSeat, device_id)` 一席位一令牌，同席位重新签发立即移除并作废旧令牌；`RejoinSeat::Player{pid}` / `Spectator{sid}` 序列化为 `{"role":"player","pid":2}` / `{"role":"spectator","sid":4}`。令牌不是自包含签名，而是房主内存账本里的高熵 bearer 凭据，绑定握手得到的稳定 `device_id`（v6.3 Q11）；房间销毁丢弃账本即全部失效。
- **账本接口**：`resolve(token, device_id)` 仅在令牌存在且设备一致时返回席位（设备不符或伪造返回 `None`，不泄露是否存在）；`revoke(seat)` 按席位作废、`revoke_token(token)` 按令牌作废（供会话层清理悬空令牌）；`token_for`、`entry`、`len`、`is_empty`、`rejoin_token_format_ok` 查询/格式检查。
- **`admit_hello` 重连优先序**：先校验 `identity.sig_algo == 房间套件`；若 `identity.rejoin_token` 命中并解析为同一角色：
  - 玩家：要求原 `pid` 仍在 `Lobby.players`、为真人且 `device_id` 与当前认证身份一致；不满足（如已被强制释放）则 `revoke_token` 并落到新成员流程；若原玩家 `online=true` 返回 `role_already_active`（不顶掉在线会话）；离线（网络掉线等待或保留/withdrawn 席位）调用 `Lobby::player_reconnected(pid, now_ms)` 恢复原席（原 `pid`、原名、`Active`、保留掉线前 ready 或保留席位重新 ready=false；若触发倒计时重排则附带大厅事件），返回沿用原 `rejoin_token` 的 `JoinGrant`。该路径不重新校验房间号/邀请票据，系列赛锁定期也可回原席，对应方案保留席位语义。
  - 观众：令牌在当前版本**不生效**（`Lobby::SpectatorSlot` 无在线字段，无法区分掉线与在线重复连接），落到新成员流程（同设备已有观众按 `role_already_active` 拒绝）；待后续给观战席补在线状态后接入 `spectator_restored`/等待队列。
- **新成员签发**：新玩家 `join_human` 成功后为 `RejoinSeat::Player{pid}` 签发令牌写入 `JoinGrant.rejoin_token`（随 `welcome` 下发）；观众当前 `None`。若极端情况下 CSPRNG 失败则 `rejoin_token=None` 不阻断入房（正常不会发生）。
- **失败/边界语义**：无效令牌、伪造令牌、另一台设备使用他人令牌均按新成员处理——隐藏房仍需有效邀请票据（返回 `invite_required`），系列赛锁定返回 `series_locked`，公开/私人房凭码/票据按新 `pid` 入房并签发新令牌；不新增长期拉黑或错误枚举。
- **测试与验证**：`cargo test -p snake-net` 77 个通过（`rejoin` 新增 4 个：签发/设备绑定/格式、同席位重签作废旧令牌、按席位与按令牌作废、多席位独立及 JSON 形状；`session` 新增 4 个：新玩家领令牌并在隐藏房以掉线/保留席位/系列赛锁定状态回原席、换设备与伪造令牌按新成员、在线重复令牌拒绝、强释后旧令牌作废并重签新令牌）；session/rejoin 无 clippy 告警。

## 2027-01-01 P2 续：观众重连令牌与原席恢复口径

- **范围**：`snake-net` 在 `lobby` 补观众在线状态、在 `session` 接入观众 `rejoin_token` 原席恢复、退出/转职令牌轮换；仍为纯离线状态层，不生成 JSON 线协议消息、不做网络 IO/TTL。
- **观战席在线状态**：`SpectatorSlot.online: bool`，入房默认 `true`；新增 `Lobby::spectator_disconnected(sid, now_ms)`（离线并保留原 `sid`/昵称/席位；重复掉线返回 `SpectatorNotOnline`；倒计时中触发 `auto_start_cancelled{reason:spectator_changed}` 后按现门禁重排）与 `Lobby::spectator_reconnected(sid, now_ms)`（置回在线并按需重排倒计时）。离线席位仍计入同设备同角色名额，避免无令牌重复入房顶出原席。
- **`admit_hello` 观众分支**：`rejoin_token` 命中 `RejoinSeat::Spectator{sid}` 且角色为观众时：要求原 `sid` 仍在 `Lobby.spectators` 且 `device_id` 与认证身份一致；原席位已不存在（主动退出/被移除）则 `revoke_token` 并按新成员处理；原观众 `online=true` 返回 `role_already_active`；离线则调用 `spectator_reconnected` 恢复原 `sid`/昵称并沿用原令牌返回 `JoinGrant`。该路径不重验房间号/票据；即使本局已开局且 `allow_midgame_spectate=false`，原在房观众仍可凭令牌回到原席（对应 v5.8 Q1），新观众仍走新成员预检被拒 `spectate_disabled`。
- **签发/作废/轮换**：新观众入房签发绑定 `Spectator{sid}` 的令牌写入 `JoinGrant.rejoin_token`；新增 `RoomSession::leave_spectator(sid, now_ms)` 移除观战席并作废旧令牌；`switch_spectator_to_player` 成功后作废 `Spectator{sid}` 旧令牌，为 `Player{pid}` 签发新令牌并新增返回 `SwitchGrant.rejoin_token`。
- **当前边界**：观众掉线/恢复的 `spectator_disconnected`/`spectator_restored` 线协议广播消息、房主 `release_spectator` 提前释放离线观众并保留令牌至有效期、观战等待态与 FIFO 优先等待队列（v6.4 Q3–Q6）仍在后续实现；`RejoinBook` 暂无过期时间字段。
- **验证**：`cargo test -p snake-net` 81 个通过（`lobby` 新增 1 个：观众离线保留席位、倒计时取消重排、重复掉线错误与离线占位；`session` 新增 3 个：关闭中途观战时观众令牌签发与原席恢复、在线重复令牌拒绝与退出作废旧令牌重签、转职轮换令牌）；target 文件无 clippy 新告警。

## 2027-01-01 P2 续：`welcome` / `room_config` 与观战恢复线协议消息口径

- **范围**：`snake-net` 新增 `messages` 模块，只组装带 `type` 标签的 JSON 消息体，不做签名、加密、发送、广播或网络 IO；`tick_ms`、`match_id`、`seed`、`board`、`cipher`、`config_digest` 与系列赛快照由 `WelcomeContext` 注入（本层尚无对局动态状态与系列赛计分器）。
- **`ProtocolMessage`**：内部标签 `type`，覆盖 `Welcome` / `RoomConfig` / `SpectatorRestored` / `SpectatorQueued` / `SpectatorWaitCancelled`，与 `handshake`/`lobby` 的标签风格一致，可 JSON 往返。
- **`welcome`**：`WelcomeMessage::for_grant` 与 `for_switch_grant` 从 `Lobby` + 授权结果构建：`proto=3`、`role`、`pid`/`sid`（缺省省略）、昵称（大厅去重后）、`room_id`、`room_phase`、`round_no`、`match_id/seed`（大厅阶段可为 null）、`tick_ms`、`board`（默认 32×24）、`cipher`（方案 schema 7 种取值）、`visibility`、`players[]`（`pid/name/join_seq/is_ai/ai_difficulty?/withdrawn/online/ready/reserved`）、`spectators[]`（`sid/name/join_seq/online`）、`config_digest`、系列赛字段（`series_id/series_mode/series_target_n/series_rounds/series_round_no/series_locked/series_score/series_status`）、`rejoin_token`。`series_locked` 以 `Lobby.series_locked` 为准；`into_waiting_next_lobby()` 设置 `spectating=false, waiting_next_lobby=true`；普通观战默认 `spectating=true`（序列化省略）、`waiting_next_lobby=false`（省略）。
- **`room_config` 与摘要**：`RoomConfigMessage::from_configs` 输出 `config_version=6.4.0`、`proto=3`、`cipher/visibility`、人数/观众上限、`allow_ai_backfill/allow_midgame_spectate/auto_start_on_ready/allow_chat/lobby_channel/allow_member_invite/allow_hotspot_mixed`、`invite_ticket_ttl_sec`、`reconnect_window_sec=45` 与 `config_digest`。`compute_config_digest(lobby, admission, psk)` 使用 `sha256("snake-room-config/1" 域内 JSON(RoomConfig, RoomAdmissionConfig, psk_sha256))`，输出 `sha256:<64 小写 hex>`；口令仅以 `snake-config-psk-v1\0psk` 哈希参与，不输出明文。`RoomSession::config_digest(psk)` 复用同一函数。
- **观战恢复消息**：`SpectatorRestored { sid, name, original_sid, reason(rejoin/wait_queue/next_lobby), lobby_backfilled }`；`SpectatorQueued { sid, position, token_expires_at, reason=seat_full, waiting_next_lobby? }`（false 时省略该字段）；`SpectatorWaitCancelled { sid, reason(token_expired/cancelled/left) }`。这些结构只为后续释放/等待队列状态机与发送层提供线协议形状，本层不维护队列或令牌 TTL。
- **限制**：`welcome`/`room_config` 尚未由 `RoomSession` 自动发送或广播；`release_spectator` 令牌保留、观战等待态与优先等待队列状态机、真实传输层仍待后续。
- **验证**：`cargo test -p snake-net` 85 个通过（`messages` 新增 4 个：`welcome` 玩家完整形状与 JSON 往返、观战等待态与转职 `welcome`、`room_config`/摘要稳定与敏感、三条观战消息 JSON 形状与往返）；`messages.rs`/`session.rs` 无 clippy 告警。

## 2027-01-01 P2 续：聊天限流与幂等去重口径

- **范围**：`snake-net` 新增 `chat` 模块（`ChatLimiter`/`ChatDedupe`/`ChatHub`，纯离线、时间与成员键由调用方注入），并在 `ProtocolMessage` 接入 `chat_ack`/`chat_throttled` 线协议形状。本层不投递频道、不维护大厅 40 条缓冲/`lobby_chat_recent`、不写录像、不做网络 IO。
- **限流（v5.1 Q12 / v6.1 Q7 / v6.3 Q15–Q17）**：按 `member_key`（调用方传 `device_id`，同设备玩家+观众共享）维护：相邻成功消息间隔 >3000ms 清零连续计数（恰好 3000ms 仍算连续短间隔）；连续短间隔累计第 3 条时从该条发出时刻起算 3000ms 限流期，期间每 500ms 最多 1 条，满 3000ms 解除并恢复 3 条额度；被拒消息（`chat_empty`/`chat_too_long`/`chat_throttled`/`chat_disabled`/`lobby_channel_disabled`/`not_in_lobby`/频道不符）不消耗、不清零、不重置、不更新 `last_msg_ts`、不延长 `retry_after_ms`；限流拒绝返回 `ChatThrottled { retry_after_ms, limit_state: throttled, burst_count, reset_after_ms }`。
- **转职/重连**：`ChatLimiter::on_switch_role` 清零连续计数并保留剩余冷却（无冷却时清空上次成功时间，下一条从第 1 条重新累计）；同设备同身份掉线重连不调用清除，状态自然保留。
- **幂等去重（v6.1 Q8 / v6.3 Q14 / v6.4 Q15–Q16）**：键为 `(ChatSender::{Host,Player(pid),Spectator(sid)}, client_msg_id)`；命中只返回首次确认的副本并置 `duplicate=true`（`channel/msg_id/ts` 保持首次值），同发送者同 id 文本不同也不重新校验文本/不占限流；不同发送者同 id 不冲突；`ChatSubmit.normalized_text` 在重复请求时为 `None`，明确提示调用方不得广播/入大厅缓冲/写录像；去重表默认保留 24h 软下限（`prune_expired` 常规回收超过 24h 记录，不计入告警）；配置容量上限时先清过期，若仍超限按 `last_used_ms` LRU 淘汰最旧并累计 `forced_evictions_total`/`last_forced_evictions` 供 `chat_dedupe_evicted(count)` 告警；观众转玩家 `migrate_spectator_to_player(old_sid,new_pid,now)` 仅迁移 24h 内记录到新 `pid` 命名空间（目标已有同 id 时保留目标），重试同一 `client_msg_id` 返回 `duplicate=true`。
- **`ChatHub::submit` 校验顺序**：`allow_chat=false` → `chat_disabled`；`lobby` 频道非等待大厅 → `not_in_lobby`，`allow_chat=true && lobby_channel=false` → `lobby_channel_disabled`；局内频道在非对局阶段 → `not_supported`；角色与频道不符 → `forbidden`；随后幂等去重 → `rules::normalize_chat_text`（空 `chat_empty`、>200 码点 `chat_too_long`）→ 限流 → 分配单调 `msg_id`、写入去重表并返回 `duplicate=false` 的 `chat_ack`。重复请求优先于文本校验与限流，因此重发相同 `client_msg_id` 即使文本为空/不同也返回原确认。
- **限制**：聊天频道的观众/玩家单向可见性投递、等待大厅 40 条环形缓冲与 `lobby_chat_recent` 补发、录像 `chat[]`/`chat_log_full`、`chat_digest` 与真实发送层不在本模块范围。
- **验证**：`cargo test -p snake-net` 93 个通过（`chat` 新增 7 个：突发 3 条触发/0.5 秒间隔/3 秒解除、>3 秒清零与恰好 3 秒边界、被拒文本与幂等重复不改变限流且回原确认、发送者作用域去重、24 小时清理与容量 LRU 告警、转职迁移与冷却保留/计数清零、开关/阶段/角色校验；`messages` 新增 1 个：`chat_ack`/`chat_throttled` JSON 形状与往返）；`chat.rs`/`messages.rs` 无 clippy 告警。

## 2027-01-01 P2 续：聊天投递、等待大厅环形缓冲与重连补发口径

- **范围**：`snake-net` 新增 `chat_room` 模块（`ChatRoom`），把 `chat` 的规则层结果落为局内/大厅消息体、收件人列表与等待大厅内存缓冲；并在 `ProtocolMessage` 增加 `chat_msg` / `lobby_chat_msg` / `lobby_chat_recent`，在 `RoomSession::JoinGrant` 增加 `network_reconnect` 标识。本模块不做真实网络发送/加密、不写录像/磁盘。
- **局内投递`chat_msg`**：字段 `msg_id`（取 `chat_ack.msg_id`）、`client_msg_id`、`from_role`（`host/player/spectator`）、`from_id`（房主/玩家为 pid，观众为 sid）、`name`（发送时大厅内的昵称）、`channel`（`player/spectator`）、`text`（规范化文本）、`ts`、`frame`。`player` 频道收件人为所有在线真人玩家（房主以 `ChatSender::Host` 表示）＋所有在线观众；`spectator` 频道收件人仅为在线观众；离线成员不列入收件人。成功局内消息 `record_in_match_chat=true`，由上层写入主机录像事件流（录像写入与 `chat_log_full` 发送不在本轮）。
- **等待大厅 `lobby_chat_msg`**：字段 `msg_id`、`msg_seq`（大厅频道独立单调序号，从 1 起）、`client_msg_id`、`from_role`、`from_id`、`name`、`text`、`ts`（不带 `channel/frame`）；收件人为所有在线在房成员。主机内存 `VecDeque` 环形缓冲上限 40（`LOBBY_CHAT_HISTORY_MAX`），超限弹出最旧；进入对局后 `lobby_chat` 返回 `not_in_lobby`，缓冲保持不清空，回等待大厅仍可补发；`record_in_match_chat=false`，绝不写录像/磁盘。`allow_chat=false` → `chat_disabled`；`allow_chat=true && lobby_channel=false` → `lobby_channel_disabled`，两者都不产生消息/不缓存/不补发。
- **幂等重复**：`ChatRoom::submit` 直接复用 `ChatHub::submit`；重复 `client_msg_id` 只返回原 `chat_ack(duplicate=true)` 且 `delivery=None`，不重复投递、不递增 `msg_seq`、不入缓冲、不写录像；被拒文本/限流同样不投递。
- **重连补发 `lobby_chat_recent`**：`{ msgs: Vec<LobbyChatMsg>, truncated: bool }`，`msgs` 按时间升序为当前缓冲（最多 40 条）；`truncated=true` 当且仅当累计大厅消息条数 `total_lobby_messages > 缓冲条数`（即已丢弃过更早消息）。`backfill_lobby_recent(phase, network_reconnect)` 仅在 `phase == Lobby`、`network_reconnect == true`、`allow_chat && lobby_channel` 且缓冲非空时返回 `Some`。同一设备同一身份要求由 `RoomSession` 的令牌恢复路径保证；新成员、主动退出/判负保留席位后凭令牌回归、被踢解除后重入、观众退出重入均不补发。
- **`JoinGrant.network_reconnect`**：仅当原席位为在座 `SeatStatus::Active` 且 `online=false`（网络掉线）后凭有效 `rejoin_token` 回原席时为 `true`；`Reserved` / `Withdrawn` 席位回归、新玩家/新观众加入为 `false`；观众有效令牌恢复因退出/被移除时令牌会作废，统一视为网络掉线重连 `true`。
- **当前边界**：本模块只生成消息体与收件人身份列表，实际传输/加密、发送确认与重试、局内录像 `chat[]`/`chat_log_full` 落盘、观众转玩家后 `from_role/from_id` 的自动更新由调用方按最新 `Lobby` 处理；`ChatRoom::on_switch_role` 仅委托去重迁移与限流，不自动改缓冲中历史消息。
- **验证**：`cargo test -p snake-net` 98 个通过（`chat_room` 新增 3 个：玩家/观众频道隔离与离线过滤、45 条大厅消息只留最近 40 条且仅掉线重连在等待大厅补发、禁用大厅/禁用聊天不缓冲不补发；`session` 新增 1 个：仅网络掉线恢复标记 `network_reconnect=true`，保留席位回归为 `false`；`messages` 新增 1 个：`chat_msg`/`lobby_chat_msg`/`lobby_chat_recent` JSON 形状与往返）；相关文件无 clippy 新告警。

## 2027-01-01 P2 续：单局聊天录像归档、`chat_log_full` 与 `chat_sha256` 口径

- **范围**：`snake-net` 新增 `chat_log` 模块（`MatchChatLog` / `ChatLogEntry` / `ChatLogFull`），并在 `ProtocolMessage` 增加 `chat_log_full`。纯内存离线结构，不写磁盘、不做传输/加密，也未改动 P1 离线练习录像 schema。
- **入账规则**：`MatchChatLog::record_dispatch` 仅记录 `ChatDelivery::InGame`；`ChatDelivery::Lobby` 与 `delivery=None`（幂等重复）返回 `false`。`record_message` 仅接受 `channel=player/spectator`，重复 `msg_id` 忽略，确保 24h 内重复请求与等待大厅消息绝不进入 `chat[]`、`chat_log_full`、`chat_sha256`。`clear()` 用于新一局隔离（每局聊天互不串）。
- **条目字段**：`msg_id, client_msg_id, from_role(host/player/spectator), from_id, name, channel(player/spectator), text(规范化), ts, frame`；不包含 `device_id`、双公钥或成员键（v6.4 Q14 A）。`full_log()` 克隆全部局内条目，主机逐条收录保证结算后可补全中途加入观众入房前历史（v4.5 Q6 A）。
- **确定性哈希**：`chat_sha256` = `SHA-256("snake-chat-log/1" || u64be(条数) || 每条 [u64be(msg_id) || u32be(len)+client_msg_id || u8(from_role) || u32be(from_id) || u32be(len)+name || u8(channel) || u32be(len)+text || u64be(ts) || u32be(frame)])`（所有字符串为 UTF-8 字节、长度前缀，整数大端），输出 64 位小写 hex；与平台字节序/JSON 键序/文本转义无关。`ChatLogFull::chat_sha256()` 复用同一算法，供各端收到 `chat_log_full` 后重算并与录像 `chat_sha256` 比对。
- **当前边界**：`chat[]` 外层录像记录 schema（`snake-record/12`）与写文件、`chat_log_full` 的广播/加密/重试、无聊天时是否输出空数组或省略字段由 P2 录像库层决定，当前不擅自规定；本模块只保证规则与消息体。
- **验证**：`cargo test -p snake-net` 101 个通过（`chat_log` 新增 2 个：大厅/重复不入账与清空隔离、固定参考向量与字段/顺序敏感；`messages` 新增 1 个：`chat_log_full` JSON 形状/往返/空日志且无 `device_id`/`pubkey` 字段）；`chat_log.rs`/`messages.rs` 无 clippy 告警。

## 2027-01-01 P2 续：被提前释放观众恢复与 FIFO 优先等待队列口径

- **范围**：`snake-net` 新增 `spectator_queue` 模块（`SpectatorQueue`），实现 v6.3 Q8 B / v6.4 Q3–Q6 的离线恢复裁决与队列状态机；不改动 `Lobby` 观战席/成员列表与 `RejoinBook`，不改线协议结构（复用 `messages` 已有 `SpectatorRestored/SpectatorQueued/SpectatorWaitCancelled`）。
- **登记与过期**：`release(sid, device_id, name, token_expires_at_ms, now_ms)` 记录被释放观众（不占名额），`now_ms >= token_expires_at_ms` 立即拒绝 `TokenExpired`；token 到期边界与 `invite` 一致（等于即过期）。待重连未入队记录过期静默移除；已入队记录过期返回 `wait_cancelled(reason=token_expired)`。
- **恢复裁决 `request_rejoin`**：仅校验 `sid` 与 `device_id` 绑定（token 本身由账号/会话层校验）；换设备/未知返回 `Invalid` 且不改记录。等待大厅或对局中 `allow_midgame_spectate=true` 且 `occupied < max_spectators` → `RestoreNow`（保留原 `sid`/昵称，未入队时 `reason=rejoin`，已入队时 `reason=wait_queue`）；已开局且 `allow_midgame_spectate=false` → 入队并置 `waiting_next_lobby=true`（不占席，不恢复）；其余满席 → 入队 `reason=seat_full`，位置为 1 起始 FIFO 序号。恢复均带 `network_reconnect=true`，等待大厅恢复预置 `lobby_backfilled=true`（实际大厅频道关闭/无缓冲时由调用方回填 `false`）。
- **空位与回大厅**：`on_slot_freed` 先清理过期入队记录，再按入队序号 FIFO 恢复 `waiting_next_lobby=false` 或回到大厅的记录；对局中禁中途观战只清理不恢复。`on_return_lobby` 按 FIFO 恢复直到满席：原 `waiting_next_lobby=true` 记录用 `reason=next_lobby`，其他用 `wait_queue`；仍未恢复的记录清除 `waiting_next_lobby` 标记，转为普通满席排队，等待后续空位。
- **取消/退出/新观众**：`cancel(sid, device_id, reason, now)` 仅匹配设备时移除，仅已入队返回 `spectator_wait_cancelled`；`forget_device` 在同设备以新观众重新入房时清理旧释放/排队记录，避免旧令牌恢复造成重复身份；同设备玩家身份不受影响。
- **当前边界**：`Lobby::release_spectator` / `RoomSession` 的房主权限校验、保留 `RejoinBook` 令牌不撤销、`spectator_left(reason=host_released_disconnected)` 广播、真实 `lobby_chat_recent` 决策与发送层仍需后续接线；当前模块不读取配置，`allow_midgame_spectate` 由调用方按最新锁定配置注入（每次开局重校验）。
- **验证**：`cargo test -p snake-net` 106 个通过（`spectator_queue` 新增 5 个：空位立即恢复与原 sid/补发标志、满席 FIFO 与空位顺序恢复、禁中途观战等待态与回大厅恢复、到期边界/取消/退出/换设备、同设备清理与队列位置）；`spectator_queue.rs` 无 clippy 告警。

## 2027-01-01 P2 续：对局内掉线超时投票状态机口径

- **范围**：`snake-net` 新增 `vote` 模块（`VoteBoard` / `VoteStart` / `VoteEligibleUpdate` / `VoteResult` / `VoteBallot` / `VotePlayer` / `VoteEvent` / `VoteError`），并在 `ProtocolMessage` 增加 `vote_start` / `vote_eligible_update` / `vote_result`。纯离线状态机，不改 `Lobby`/`RoomSession`，不做网络发送、录像落盘与 `player_forfeit` 结算。
- **资格与计时**：仅非主机玩家掉线超时进入投票；`disconnect(target_pid, wait_ms, now_ms)` 由调用方传入锁定配置的 20~60 秒等待上限。每轮 `vote_start` 的 `eligible[]` 固定为“当前在线且不在 `VoteBoard` 任何未决事项中的真人，且不是目标 pid”（AI 无票、不计分母；其他 pending 掉线者暂不计入）；重连者从下一轮起参与，窗口内被剔除者本轮也不回补。窗口固定 `VOTE_WINDOW_MS=20_000`，冷却固定 `VOTE_COOLDOWN_MS=30_000`。
- **开轮**：`tick(now_ms, players, frame)` 负责等待超时（`auto=false`）、判定窗口 `auto=true` 与冷却期满 `auto=true` 自动开下一轮；无任何有效真人投票者时不发 `vote_start`、不进入冷却，状态置 `WaitingForVoter` 并保持暂停（`paused()` 恒为 `matters` 非空），待有投票权真人恢复在线后由 `tick` 自动开启新一轮。
- **`decide` 校验与结算**：`vote(target, voter, round, choice, now)` 仅在本轮 `Voting` 状态且 `now < deadline_ms` 时受理，否则 `vote_closed`；冷却期内若 `vote_round == 当前轮+1` 返回 `vote_cooldown`，已结束轮次的迟到票仍为 `vote_closed`；非本轮 `eligible` 返回 `not_eligible`，同轮重复返回 `already_voted`。判负票严格过半 `forfeit_votes * 2 > eligible.len()` 立即结束并移除事项；剩余 `eligible` 全投完（或窗口内剔除后全投完）→ 继续等待并进入 30 秒冷却；20 秒到期由 `tick` 结算：`timed_out=true`，未投者 `choice=keep_waiting, voted=false`，进入 30 秒冷却；冷却期满自动开 `round+1`，无轮数上限。
- **窗口内投票人掉线**：`on_voter_disconnected(voter_pid, now_ms)` 对所有进行中且到期的轮次先结算到期，对未到期且包含该投票人的轮次：从 `eligible[]` 移除、作废其票、记录到 `removed_voters[]`、发出 `vote_eligible_update`（`removed_pid`、新分母、剩余 `votes_received`、原 `vote_deadline_ms` 不变），再按新分母即时判断：严格过半 → `vote_result(forfeit=true, early_closed_reason="majority")`；剩余全投完 → `vote_result(forfeit=false, early_closed_reason="all_voted")` 并冷却；`eligible` 为空 → `vote_result(forfeit=false, early_closed_reason="no_valid_voter")`、无 `cooldown_until_ms`、事项保留在 `WaitingForVoter`（仍保持暂停）。
- **票面与重连**：`VoteResult.votes[]` 仅列最终有效分母内的投票人（`voter_pid/alive/choice/voted`，`alive` 为开轮时快照；已死亡真人票权等权）；`removed_voters[]` 单列被剔除者且其票不进入 `votes`。多人掉线各事项独立（按 `target_pid` 排序稳定输出）；`reconnected(target_pid)` 仅关闭该目标事项并取消其冷却/待开启投票，不修改其他事项当前轮 `eligible[]`。
- **当前边界**：不广播 `paused`/`resumed`（`paused.pending[]` 映射由会话层后续接线）、不执行 `player_forfeit`/房主解散结算、不处理中继同意暂停对全部计时的冻结（调用方冻结期间不得推进 `tick` 时间）、不把 `vote_start`/`vote_result` 写入录像事件流、不传输/加密。
- **验证**：`cargo test -p snake-net` 114 个通过（`vote` 新增 7 个：单投票人严格过半与校验错误码、严格过半/全投完/冷却自动轮、到期未投按继续等待与冷却、投票人掉线剔票重算与下一轮参与、无有效投票人保持暂停与恢复开轮、多人独立事项与重连当前轮排除、初始无真人投票者无限等待；`messages` 新增 1 个：三类投票消息 JSON 形状与往返）；`vote.rs`/`messages.rs` 无 clippy 告警。

## 2027-01-01 P2 续：系列赛计分、资格与摘要账本口径

- **范围**：`snake-net` 新增 `series` 模块（`SeriesLedger` / `SeriesConfig` / `RoundInput` / `SeriesSummary` / `SeriesTerminationReason` / `SeriesNoChampionReason` / `LastChoice` 等）。纯离线账本，不改 `Lobby`/`RoomSession`，不落盘、不做 30 秒选择定时器与发送层。
- **模式与参数**：复用 `messages::SeriesMode` 与 `SeriesStatus`。`first_to_n` 目标 N=1~7（默认 3）；`fixed_rounds` 目标局数 M=2~9（默认 3）；越界返回 `InvalidTargetN`/`InvalidRounds`。`casual`/`standalone` 不累计胜场/积分，`should_write_summary()` 恒为 `false`（非竞争模式中止/完成也不写摘要）。
- **单局得分**：`record_round(RoundInput { match_id, winner, alive, active, forfeited_by })` 中 `winner=Some(pid)` 为胜、`None` 为平局；未知 pid 返回 `UnknownPlayer`；已非 Active 返回 `AlreadyFinished`。`first_to_n` 胜者胜场 +1（平局不加）；`fixed_rounds` 胜者 +3 分，平局时 `alive` 过滤为已注册且未 `withdrawn` 后非空则各 +1，否则对 `active` 同过滤后各 +1（全体无存活平局含已死亡真人与 AI，但 `withdrawn`/已移除 AI 不加）。`RoundAward { pid, points, win }` 与 `SeriesRoundRecord` 记入摘要 `rounds[]`。
- **达标与结算**：`first_to_n` 仅未 `withdrawn` 的胜者达 N 胜立即 `series_completed` 并夺冠；`fixed_rounds` 打满 M 局后 `resolve_normal(series_completed)`。`finish_normal(reason)` 用于正常终止（房主掉线等）：0 局 → 全部并列无冠军（`zero_rounds_all_tied`）；无有资格者 → `no_qualified_players`；仅 1 名有资格者直接冠军；否则按胜场（`first_to_n`）或积分（`fixed_rounds`）取最高，唯一最高者冠军，并列 → `tied` 无冠军。`abort(reason)` 记 `aborted`、`series_complete=false`、无冠军且 `no_champion_reason=series_aborted`，保留既有局与积分；`should_write_summary()` 仅在竞争模式且状态非 Active 时为真。
- **退出与唯一有资格者**：`set_withdrawn(pid, bool)` 保留积分、切换 `qualified = !withdrawn` 并可由回归恢复资格；`last_choice_prompt()` 仅在 Active、竞争模式、已打≥1 局且唯一有资格者为真人时返回其 pid；`apply_last_choice(pid, FinishNow)` → `finish_now` 冠军，`Continue` 保持 Active（后续回大厅/每局后仍可再次提示）；唯一有资格者为 AI 时 `record_round`/`set_withdrawn` 后自动以 `finish_now` 结束并夺冠，无弹窗。
- **摘要字段**：`SeriesSummary` 含 `series_id/series_mode/rounds_played/rounds[]/standings[]/series_status/series_complete/series_winner/termination_reason/no_champion_reason`；`SeriesStanding { pid, is_ai, withdrawn, qualified, wins, points }`。`termination_reason` 枚举：`series_completed/finish_now/host_disconnect_forfeit/host_lobby_timeout/host_disbanded/host_ended`；`no_champion_reason` 枚举：`series_aborted/zero_rounds_all_tied/no_qualified_players/tied`。
- **当前边界**：不维护 `series_id` 生成/递增、席位锁定与 `series_locked`、开局门禁、唯一有资格者 30 秒弹窗定时器与掉线自动超时、每局录像 `series_score/series_round_no` 写入、录像库 `series_summary` 落盘/去重/清理配额及保存端 `host_local`/`online_peer`/`host_backfill` 字段。
- **验证**：`cargo test -p snake-net` 122 个通过（`series` 新增 8 个：配置范围与休闲/独立不累计不写摘要、先胜 N 局与平局不计胜、提前正常结算/并列/退出者排除、固定 M 局胜/平存活者与全死全员计分、并列无冠军/0 局/中止、唯一真人继续与立即夺冠及回归恢复、AI 唯一直接夺冠、摘要 JSON 序列化与未知玩家拒绝）；`series.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：掉线暂停协调器与中继同意暂停冻结口径

- **范围**：`snake-net` 新增 `pause` 模块（`PauseCoordinator` / `PauseEvent` / `PauseTick`），并在 `ProtocolMessage` 增加 `paused` / `resumed`；复用 `vote::VoteBoard`，不改 `Lobby`/`RoomSession`，不落盘、不传输、不做 `player_forfeit` 结算。
- **暂停与 pending**：`on_disconnect(pid, wait_ms, now, frame)` 登记等待重连（已在 pending 则返回空），输出 `paused { reason, who, deadline_ms, frame, pending[] }`：单个事项 `reason=disconnect`，多个 `multi_disconnect`；`who` 为触发本次更新的玩家，顶层 `deadline_ms` 取 `who` 的等待截止（不在 pending 时取首项）；`pending[]` 按 `target_pid` 升序，每项 `target_pid / deadline_ms（等待重连截止）/ vote_round / vote_deadline_ms?（进行中投票轮）/ cooldown_until_ms?（冷却期）`，未进入对应阶段时字段省略。掉线同时调用 `VoteBoard::on_voter_disconnected` 将其从其他事项进行中的投票轮剔除并重算，先输出对应 `vote_eligible_update` / `vote_result`，再输出 `paused`。
- **恢复与判负**：`on_reconnect(pid, now, frame)` 调用 `VoteBoard::reconnected` 关闭其事项并取消冷却/待开启投票；仍有 pending → 输出更新后的 `paused`，全部清空 → 自动输出 `resumed { frame }`。`decide(target, voter, round, choice, now, frame)` 委托 `VoteBoard::vote`，有事件且仍有 pending → 输出更新后的 `paused`；判负移除最后一个事项 → 输出 `resumed`。`tick(now, players, frame)` 推进投票计时，有事件时同步附带 `paused` 更新或 `resumed`。`game_paused()` 在 pending 非空或中继同意暂停期间为真（中继暂停解除但仍有 pending 时仍为真）。
- **中继同意暂停冻结**：全局冻结时钟以逻辑时间 `logical_now(wall) = wall - frozen_total` 表示（暂停期间冻结在进入时刻）；`relay_consent_begin(request_id, now)` 最多 30 秒（`RELAY_CONSENT_PAUSE_MAX_MS`），已有暂停时返回 `false`；期间 `tick` 不推进 `VoteBoard`、不产生事件；`relay_consent_end(now)` 解除并把实际冻结时长（封顶 30 秒）计入 `frozen_total`；`tick` 在墙钟到达 30 秒上限时自动解除并通过 `PauseTick.relay_consent_expired=Some(request_id)` 通知调用方广播超时。所有逻辑截止时间（等待重连、20 秒投票窗口、30 秒冷却）换算墙钟输出时统一加 `wall_offset`，实现剩余时间顺延；中继暂停期间新登记的掉线等待逻辑截止为 `logical_at + wait_ms`，解除后才继续流逝。
- **当前边界**：不实现 `relay_consent_pause` / `relay_consent_resume` 消息体与发送、中继选举、`player_forfeit`/房主解散结算、录像事件写入、`Lobby`/`RoomSession` 接线与真实传输；`decide` 在冻结期间仍按冻结逻辑时间受理（窗口不流逝）。
- **验证**：`cargo test -p snake-net` 128 个通过（`pause` 新增 5 个：掉线暂停与重连恢复、多事项与投票中掉线剔票重算、判负移除/继续等待冷却更新 pending 与自动恢复轮次、中继暂停冻结等待/投票/冷却并 30 秒超时解除、冻结封顶 30 秒与暂停期间掉线等待保留；`messages` 新增 1 个：`paused`/`resumed` JSON 形状与往返）；`pause.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：中继候选同意与 30 秒超时口径

- **范围**：`snake-net` 新增 `relay_consent` 模块（`RelayConsentManager` / `RelayCandidate` / `RelayConsentEvent` / `RelayConsentError`），并在 `ProtocolMessage` 增加 `relay_consent_req` / `relay_consent` / `relay_consent_pause` / `relay_consent_resume` / `relay_elected`。纯离线状态机，不做发送/计时器/路径切换/录像。
- **候选资格与顺序**：`RelayCandidate { pid, addr, online, public_reachable, is_host, is_desktop, auto_accept }` 仅 `online && public_reachable && !is_host && is_desktop` 合格；排除 `rejected` 与当前 `elected`；按 pid 最小者优先（确定性）；`auto_accept=true` 直接输出 `relay_elected(auto=true)` 并记入 `elected`，不弹窗、不暂停；无合格候选时 `start` 返回 `Exhausted`。
- **提问与线协议**：对局中（`in_match=true`）先输出 `Pause(RelayConsentPause { room_id, request_id, candidate_pid, expires_ms=now+30000, reason=relay_consent })`，再输出 `Request { candidate_pid, msg: RelayConsentReq { room_id, host_pubkey, expires_ms, request_id } }`；等待大厅（`in_match=false`）只发 Request。`request_id` 由 1 起单调递增，跨轮次/候选不复用。
- **回应结算**：`on_consent(request_id, candidate_pid, accept, now, candidates)`。先校验活动请求与候选 pid；`now >= expires_ms` 返回 `LateResponse` 且不改变状态（等 `tick` 生成 `timeout` 结算）。`accept=true` → `Resume(result=Accepted, next_candidate=false)` + `Elected(peer_id, addr, auto=None)`；`accept=false` → 加入拒绝名单、`Resume(result=Rejected, next_candidate)`；若存在下一合格候选则立即推进：新 `request_id`、新 `expires_ms=now+30000`，对局中再次先 `Pause` 再 `Request`，或下一候选自动同意直接 `Elected(auto=true)`。`tick(now,candidates)` 在 `now >= expires_ms` 按 `Timeout` 同样加入拒绝名单并推进；无活动请求/未到期返回空，不二次结算。
- **错误口径**：无活动请求时 `request_id <= last_request_id` 返回 `LateResponse`，否则 `NoActiveRequest`；活动请求不匹配时更小 id 为 `LateResponse`、更大 id 为 `NoActiveRequest`；候选人非当前候选为 `CandidateMismatch`。
- **当前边界**：不生成 `relay_changed`、不执行路径切换/启动内嵌 relay、不处理手动自建中继输入、不写录像、不做真实发送与计时器；与 `pause::PauseCoordinator` 的联动由会话层在收到 `Pause`/`Resume` 事件时调用 `relay_consent_begin/end` 完成。
- **验证**：`cargo test -p snake-net` 135 个通过（`relay_consent` 新增 6 个：候选过滤与自动同意、对局中 pause+req 及同意、拒绝推进与超时推进、自动同意下一候选、等待大厅无 pause 与超时结算、重新评估跳过已选中继；`messages` 新增 1 个：五类中继消息 JSON 形状与往返）；`relay_consent.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：观众离席与房主提前释放观战席位口径

- **范围**：`snake-net` 新增 `spectator_exit` 模块（`SpectatorExitCoordinator` / `SpectatorReleaseError`），并在 `ProtocolMessage` 增加 `spectator_left`。纯离线协调器，内部持有 `SpectatorQueue` 供后续原席恢复。
- **掉线登记**：`spectator_disconnected(sid, device_id, name, token_expires_at_ms, wait_ms, now, phase)`：等待大厅掉线立即设 `deadline_ms=now+wait_ms`；对局中掉线 `deadline_ms=None`，整局保留席位/身份，不启动倒计时。同一 `sid` 已在等待时重复调用返回 `false` 且不重置倒计时。`spectator_reconnected(sid, device_id)` 仅设备匹配时移除等待并返回 `true`，换设备不修改。
- **房主提前释放**：`release_spectator(requester_pid, target_sid, now, phase)` 依次校验 `NotHost`（`requester_pid != host_pid`）、`NotInLobby`（`phase != Lobby`）、`NotPendingSpectator`（无该 `sid` 或仍为对局中保留、尚未进入等待大厅倒计时的观众）。成功后移除待重连记录，输出 `SpectatorLeft { sid, reason: HostReleasedDisconnected }`；调用 `SpectatorQueue::release` 保留原 `sid`/令牌至原 `expires_at`（未过期才入队；过期/重复忽略队列错误但仍广播 left）。不拉黑、不消耗/作废票据；同设备重连后按 `SpectatorQueue` 规则恢复原 `sid` 或排队。
- **等待大厅超时**：`tick_lobby_timeout(now, phase)` 仅在 `phase=Lobby` 时对所有 `deadline_ms <= now` 的等待观众按 `sid` 升序输出 `spectator_left(lobby_timeout)` 并移除；不登记 `SpectatorQueue`（之后按新观众重入、不补发历史）。`phase=Playing` 时返回空，不推进任何大厅倒计时。
- **回大厅**：`on_return_lobby(allow_midgame_spectate, now)` 仅处理对局中掉线的等待记录：`false` → 移除并输出 `spectator_left(round_end_unreconnected)`（不入队）；`true` → 设为大厅等待并从 `now` 起启动该观众的 `wait_ms` 倒计时，后续由 `tick_lobby_timeout` 按 `lobby_timeout` 释放。
- **当前边界**：不维护大厅完整成员列表、观战席占用计数、黑名单与票据；不改 `Lobby`/`RejoinBook`/`RoomSession`；不发送消息、不写录像；`kick` 对 pending 观众应返回 `use_release_spectator`、`on_slot_freed`/`spectator_restored` 广播仍由 `SpectatorQueue` 调用方处理。
- **验证**：`cargo test -p snake-net` 141 个通过（`spectator_exit` 新增 5 个：房主校验/原席恢复/换设备、过期令牌不入队、等待大厅超时与重连取消、对局中关闭中途观战回大厅释放、对局中开启中途观战回大厅启动倒计时；`messages` 新增 1 个：`spectator_left` 三种原因 JSON 形状与往返）；`spectator_exit.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：踢人/拉黑与解除拉黑离线口径

- **范围**：`snake-net` 新增 `kick` 模块（`KickCoordinator` / `KickTarget` / `PlayerEntry` / `SpectatorEntry` / `PlayerPresence` / `BanEntry` / `KickError` / `KickConfirmation` / `KickOutcome` / `LinkedEffect` / `UnbanOutcome` / `device_fingerprint`），并在 `ProtocolMessage` 增加 `kicked` / `member_kicked` / `session_evicted` / `member_unbanned`。纯离线协调器，不发送、不落盘、不改 `Lobby`/`RoomSession`/`RejoinBook`。
- **名册与拉黑名单**：`KickCoordinator::new(host_pid, max_spectators)` 默认等待大厅、允许中途观战、未锁定、系列赛代数 0；`upsert_player(pid, name, device_id, PlayerPresence)` / `upsert_spectator(sid, name, device_id, online)` 同步名册，`set_phase` / `set_allow_midgame_spectate` / `set_series_locked` / `set_series_generation` 同步房间状态。拉黑按 `device_id`（`BTreeMap<String, BanEntry>`），`BanEntry` 记录 `role/pid/sid/name/banned_at_ms/series_generation`；`is_banned`/`ban`/`banned_devices`/`ban_count` 供准入层拒 `kicked`，解除仅 `unban` 或房间销毁。
- **踢人校验**（`kick_confirmation` 与 `execute_kick` 共用）：`requester_pid != host_pid` → `not_host`；`Player(host_pid)` → `cannot_kick_host`；目标不在名册 → `target_not_found`；玩家在对局中（含离线保留席位）→ `player_not_kickable_in_game`；等待大厅掉线等待重连中的玩家 → `target_pending_reconnect`（v6.0 Q3 A）；等待大厅掉线倒计时中的观众 → `use_release_spectator`（v6.2 Q8 C，改用 `release_spectator` 不拉黑）。对局中掉线保留席位的观众可被踢并立即释放（R134）。
- **确认清单（R166/R172）**：`KickConfirmation.other_identities` 列出同设备在本房的全部其他身份（排除目标本身，按玩家 pid、观众 sid 升序）：玩家 `Online`/`DisconnectWaiting`/`Reserved`/`Withdrawn`，观众 `SpectatorOnline`/`SpectatorDisconnectWaiting`；仅有离线保留席位/`withdrawn` 身份无活跃会话时也列出（拉黑生效但席位不自动释放）。`execute_kick` 先采集同一份清单再变更，保证“无提示不联动”。
- **执行踢人**：被踢玩家 `PlayerPresence` 置为 `Reserved`（保留 pid/昵称/原席位并占名额，非系列赛同样保留 v5.7 Q8 B；已为 `Reserved`/`Withdrawn` 保持不变），观众立即移出观战席；目标设备写入拉黑名单（`device_id=None` 时不拉黑、不联动）。`KickOutcome { target_role, pid, sid, name, device_id, device_fp, banned, seat_preserved, same_device_roles, linked, pending_removals }`；`kicked_message()`→`kicked(host_kick)`，`member_kicked()`→`member_kicked(device_fp, same_device_roles[])`，`evictions()`→每个联动会话一条 `session_evicted(same_device_kick, immediate_forfeit)`。
- **同设备联动 `LinkedEffect`**（v5.9 Q4 B / v6.0 Q5 A）：对局中在线或掉线等待中的同设备玩家 → `PlayerMatchForfeit { pid, cancelled_disconnect_wait }`（`voluntary_forfeit` 判负离房、保留席位与系列赛积分）；等待大厅在线或掉线等待中的同设备玩家 → `PlayerLobbyExit { pid, seat_released, cancelled_disconnect_wait }`（非系列赛 `seat_released=true` 移出玩家名册；`series_locked=true` 时置 `Reserved` 保留席位/积分）；同设备在线或掉线的观众 → `SpectatorReleased { sid, cancelled_disconnect_wait }`；掉线等待/投票/冷却中的会话记为 `cancelled_disconnect_wait=true`，其 pid 进入 `pending_removals`（升序）供 `PauseCoordinator`/`VoteBoard` 接线移除 `paused.pending[]` 与当前轮投票/冷却。仅离线 `Reserved`/`Withdrawn` 身份不产生联动。
- **解除拉黑 `unban(requester_pid, device_id)`**：非房主 `not_host`，不在名单 `not_banned`。只移除拉黑，不豁免口令/票据。观众：观战席空位按 `max_spectators - 名册观众数`（掉线等待中仍占席）；空位为 0 → `can_rejoin_now=false, reason=spectator_full`；对局中且 `allow_midgame_spectate=false` → `midgame_spectate_disabled`；其余（等待大厅或对局中允许中途观战且有空位）→ 立即可再观战。玩家：等待大厅（含 `series_locked=true` 可回原席，不算新玩家）→ `can_rejoin_now=true`，`seat_reserved` 表示该 pid 仍在名册且为 `Reserved`/`Withdrawn`，`preserved_pid=Some(pid)`；对局中 → `round_in_progress`（须等本局结束回等待大厅）。`new_series_since_ban = 当前 series_generation != BanEntry.series_generation`；`to_member_unbanned(preserved_series_score)` 输出 `member_unbanned { role, pid, sid, by="host", can_rejoin_now, reason?, seat_reserved, preserved_pid?, preserved_series_score?, series_generation }`。
- **设备指纹**：`device_fingerprint(device_id) = SHA-256("snake-device-fp/1" ‖ device_id)` 前 16 位小写 hex，用于 `member_kicked.device_fp` 与界面展示，不暴露 `device_id` 原文，不进入录像（R209）。
- **当前边界**：不持有系列赛积分（`preserved_series_score` 由 `SeriesLedger` 填）、票据、`rejoin_token` 与暂停/投票状态机本身；`player_forfeit`/`leave_lobby`/`spectator_left` 等其他广播由对应层按 `LinkedEffect` 生成；未接 `Lobby` 成员列表/观战席计数/票据/`use_release_spectator`、`PauseCoordinator.pending` 移除、发送层与录像。
- **验证**：`cargo test -p snake-net` 149 个通过（`kick` 新增 7 个：房主权限与掉线守卫、等待大厅踢玩家拉黑保留席位、踢观众联动在线玩家非系列赛释放/系列赛保留、掉线等待会话取消（大厅与对局中）、对局中只能踢观众与联动判负/掉线观众、确认清单列出全部离线身份与无设备目标、`unban` 各类准入判定与跨系列赛；`messages` 新增 1 个：`kicked`/`member_kicked`/`session_evicted`/`member_unbanned` JSON 形状与往返）；`kick.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：对局判负离房（`player_forfeit`）离线口径

- **范围**：`snake-net` 新增 `forfeit` 模块（`ForfeitCoordinator` / `ForfeitError` / `ForfeitOutcome`），并在 `ProtocolMessage` 增加 `player_forfeit`（`ForfeitReason::{VoluntaryForfeit, DisconnectForfeit}`、`PlayerForfeit`）。纯离线协调器，不发送、不落盘、不改 `Lobby`/`RoomSession`/`RejoinBook`。
- **阶段与名册**：`ForfeitCoordinator::new(host_pid)` 初始 `RoomPhase::Lobby`；`begin_match(pids)` 置 `Playing` 并登记本局玩家名册、清空上一局判负集合；`return_to_lobby()` 清空名册与判负集合并回 `Lobby`（等待大厅退出/观众离席不判负）。
- **判负入口**：`forfeit(pid, reason, frame, series_score_before)` 与 `forfeit_via_same_device_kick(pid, frame, series_score_before)`（固定 `reason=voluntary_forfeit`、`via_same_device_kick=Some(true)`，供 `kick::LinkedEffect::PlayerMatchForfeit` 接线）。主动退出（按钮“退出房间”，含已死亡玩家 v6.4 Q24 A）与掉线超时投票判负（`vote_result.forfeit=true`）同权：保留原 pid/昵称/原席位与系列赛积分（`reserved_seat=true`，不拉黑、占玩家名额），其余玩家继续对局至正常结束，随后 `forfeited_by[]` 进入 `end` 结算。
- **剩余人数与结算信号**：`remaining_players = roster - forfeited`（升序）；`continued = remaining.len() > 1`；`remaining.len()==1` → `continued=false` 且 `last_player_remaining=Some(true)`（立即停止 tick，进入 `last_player_remaining` 结算）；`remaining.len()==0` → `continued=false` 且 `last_player_remaining=None`。`ForfeitOutcome { message, continued, last_player_remaining, match_ended, forfeited_by }`，其中 `match_ended = !continued`，`forfeited_by` 为累计升序列表。
- **校验与错误码**：非 `Playing` → `NotInMatch`（`not_in_match`）；不在名册 → `UnknownPlayer`（`unknown_player`）；`pid == host_pid` → `HostMustDisband`（`host_disband_required`，房主对局中只能“退出并解散房间”，走 `host_disbanded` + `room_closing`，不发送 `player_forfeit`）；已判负 → `AlreadyForfeited`（`already_forfeited`）。
- **消息形状**：`PlayerForfeit { pid, reason, continued, frame, series_score_before: Option<u32>, remaining_players: Vec<u8>, reserved_seat: bool, via_same_device_kick: Option<bool>, last_player_remaining: Option<bool> }`；可选字段为 `None` 时 `skip_serializing_if`，JSON 标签 `player_forfeit`。`series_score_before` 由 `SeriesLedger` 注入（非系列赛为 `None`）。
- **当前边界**：不计算胜负/分数/名次/系列赛积分，不追踪蛇存活（只认名册与已判负集合），不改席位/重连票据（调用方按 `reserved_seat` 不释放），不执行 `end(reason=last_player_remaining)` 结算，不写录像、不发送消息。
- **验证**：`cargo test -p snake-net` 156 个通过（`forfeit` 新增 6 个：主动退出继续对局与字段、大厅/房主/未知/重复拒绝、剩 1 人 `last_player_remaining`、掉线投票判负与累计、同设备踢出联动标记与守卫、回大厅与下一局重置；`messages` 新增 1 个：`player_forfeit` 三种情形 JSON 形状与往返）；`forfeit.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：对局结算 `end` / 房间销毁 `room_closing` 与掉线判负口径修正

- **范围**：`snake-net` 新增 `settle` 模块（`PlayerResult` / `SettleInput` / `SettleError` / `settle_match` / `closing_for_end_end_reason` / `closing_for_end`），并在 `ProtocolMessage` 增加 `end`（`EndMessage`、`EndReason`、`EndOutcome`）与 `room_closing`（`RoomClosing`、`RoomClosingReason`）。纯离线规则，依赖工作区内 `snake-core`（自有 GPL-3.0 代码，无新增第三方依赖）。
- **正常结束判定**：`normal`/`time_up`/`board_full`/`last_player_remaining` 只把仍在房且未判负的玩家（含已死亡）交给 `snake_core::decide`（按 filtered 顺序取回 pid）：0 存活判平；唯一存活且无已死亡玩家直接胜（0 分也胜）；唯一存活且存在已死亡玩家时严格高于死亡最高分才胜、相等平局、低于则死亡最高分者胜/并列平局；`time_up`/`board_full` 多人存活时所有在房未判负玩家（含已死亡）比最高分。
- **判负类结束**：`disconnect_forfeit`/`voluntary_forfeit`/`host_disbanded` 在其余仍存活且未判负玩家中取最高分，唯一最高胜、同分平局、无存活平局；已死亡玩家分数保留在 `scores[]` 但不参与本次结算。
- **`aborted`**：`outcome=aborted`、`winner=null`，不计胜负。
- **字段口径**：`EndMessage { match_id, round_no, series_id(可 null), series_round_no, outcome, winner(可 null), scores[](pid 升序含死亡/判负者), reason, forfeited_by[](结算时升序去重), series_complete, series_status, series_aborted_reason?(None 不序列化), series_winner(可 null), series_score[](pid 升序), withdrawn[], total_frames, chat_log_sha256 }`；`series_*`/`withdrawn[]`/`total_frames`/`chat_log_sha256` 由 `SeriesLedger`/调用方注入。
- **输入校验**：`EmptyRoster`（`empty_roster`）、`DuplicatePid(pid)`（`duplicate_pid`）、`NonContiguousPids`（`non_contiguous_pids`，名册须为 pid 1..=N 升序连续且非 0）、`UnknownForfeitedPid(pid)`（`unknown_forfeited_pid`）。
- **`room_closing` 时机**：`closing_for_end` 仅对 `host_disbanded` → `host_disbanded`、`aborted` → `aborted` 生成；单局正常结算不销毁房间不发 `room_closing`；`disconnect_forfeit` 返回 `None`（投票判负不销毁房间；房主掉线超时由各端本地销毁，不发也不等 `room_closing`）；等待大厅“结束房间”/房主掉线超时分别用 `RoomClosing::host_closed`/`host_lobby_timeout`，房主掉线超时对局内原因常量为 `host_disconnect_forfeit`。
- **口径修正**：`ForfeitCoordinator::forfeit(..., ForfeitReason::DisconnectForfeit, ...)` 按 v5.0 Q3 A / `vote_result` 行“`forfeit=true` 则立即结束本局（`disconnect_forfeit`）”改为立即结束本局（`continued=false`，不附 `last_player_remaining`）；`VoluntaryForfeit`（主动退出与同设备踢出联动）维持其余玩家继续、仅剩 1 人时 `last_player_remaining=true`。
- **当前边界**：不计算系列赛积分/冠军/摘要落盘，不写录像，不改 `Lobby`/席位/票据，不发送消息、不执行计时器。
- **验证**：`cargo test -p snake-net` 164 个通过（`settle` 新增 7 个：正常结束统一 `decide`、`time_up`/`board_full`/全灭、`disconnect_forfeit` 剩余存活结算与平局、`host_disbanded` 系列赛字段透传、`aborted` 与 `forfeited_by` 规范化、输入校验错误码、`closing_for_end` 映射；`messages` 新增 1 个：`end`/`room_closing` 全部标签 JSON 形状与往返；`forfeit` 调整 1 个掉线判负用例）；`settle.rs`/`forfeit.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：开局 `start` / 回等待大厅 `return_lobby` / 新系列赛 `new_series` 消息组装口径

- **范围**：`snake-net` 新增 `round_flow` 模块（`build_start` / `build_return_lobby` / `build_new_series` / `is_series_locked` / `RoundFlowError`），并在 `ProtocolMessage` 增加 `start`（`StartMessage`）、`return_lobby`（`ReturnLobbyMessage`）、`new_series`（`NewSeriesMessage`）。纯离线消息组装，不改 `Lobby` 状态、不发送。
- **`start` 前置**：`lobby.phase == Playing`（已由 `Lobby::start_manual`/倒计时产生 `StartMatch`），`WelcomeContext.match_id` 非空且 `seed` 已注入，否则 `not_in_match`/`missing_match_context`；`round_no = lobby.round_no`、`frame = 0`；`room_kind` 按本局真人数量固化（≥2 真人 `multiplayer`，1 真人 + AI `human_vs_ai`）；`spawn_assignments[]` 由 `snake_core::assign_spawns` 为 `SeatStatus::Active` 在座玩家生成，保留/已退出席位不参赛（在座不足 2 人或无真人 `not_enough_players`）。
- **`start` 系列赛字段**：仅进行中的 `first_to_n`/`fixed_rounds`（`series_id` 存在且 `series_status=active`）带 `series_locked=true`、`series_round_no = series_round_no + 1`、`series_score` 原样；`casual` 带 `series_mode=casual`、`series_id=null`、`series_round_no=0`、`series_score=[]`、`series_locked=false`；`standalone` 或系列赛 `completed`/`aborted` 后一律降级为 `series_id=null, series_mode=standalone, series_round_no=0, series_score=[], series_locked=false`（v4.9 Q4 C）。说明：`SeriesSnapshot` 无 `series_complete` 字段，完成态由 `series_status=completed` 表示。
- **`return_lobby`**：`lobby.phase == Lobby` 否则 `not_in_lobby`；`players[]`/`spectators[]` 复用 `WelcomePlayer`/`WelcomeSpectator` 槽位映射；`standings[]` 取 `Lobby.standings`；`withdrawn[]` 为 `SeatStatus::Withdrawn` 玩家 pid 升序去重；`series_complete = series_status==completed`；`series_locked = is_series_locked(snapshot)`；`allow_spectator_to_player = !series_locked && seats_free > 0`；`can_start_new_series = !series_locked`；`can_start_standalone = true`；非系列赛（`casual`/`standalone`）`series_id=null`、`series_score=[]`、`series_round_no=0`、`series_complete=false`、`series_status=active`。未纳入 `series_champion` 展示字段（方案仅在消息表出现一次且类型未定义）。
- **`new_series`**：仅等待大厅（否则 `not_in_lobby`）；模式仅 `first_to_n`（`target_n` 1~7，默认 3）或 `fixed_rounds`（`rounds` 2~9，默认 3），由 `series::SeriesConfig::validate` 校验；`casual`/`standalone`、越界、或带不相关参数（`first_to_n` 带 `rounds`、`fixed_rounds` 带 `target_n`）返回 `invalid_series_config`；输出 `series_round_no=0`、`series_score=[]`、`series_status=active`、`series_locked=true`，只填对应模式的 `series_target_n`/`series_rounds`。
- **错误码**：`not_in_lobby`、`not_in_match`、`missing_match_context`、`not_enough_players`、`invalid_series_config`；提供 `impl From<RoundFlowError> for &'static str`。
- **当前边界**：不推进 tick、不写录像、不改 `Lobby` 状态、不生成 `match_id`/`frame_seed`、不计算系列赛积分（`SeriesLedger` 负责）、不发送消息、不处理开局门禁校验本身（由 `Lobby::start_gate` 负责）。
- **验证**：`cargo test -p snake-net` 172 个通过（`round_flow` 新增 7 个：进行中系列赛 `start` 字段与出生槽位可复算、`casual`/已结束/已中止降级与 `human_vs_ai`、阶段与上下文缺失/空串拒绝、进行中系列赛回大厅锁定与禁用转职、系列赛结束后解锁/满座/非系列赛回大厅、`new_series` 合法与越界/冲突参数、`is_series_locked` 组合；`messages` 新增 1 个：`start`/`return_lobby`/`new_series` JSON 形状与往返）；`round_flow.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。
## 2027-01-01 P2 续：强制释放保留席位 `seat_released` 与确认/倒计时/系列赛联动口径

- **范围**：`snake-net` 新增 `seat_release` 模块（`release_reserved_seat` / `seat_release_confirmation` / `same_device_spectators` / `SeatReleaseError` / `SeatReleaseBlock` / `SeatReleaseConfirmation` / `SeatReleaseOutcome` / `SameDeviceSpectator` / `PreservedSeriesScore` / `SeatReleaseAuditEvent` / `StartGateStatus`），并在 `ProtocolMessage` 增加 `seat_released`（`SeatReleased`、`SeatReleaseReason::HostForceRelease`）。纯离线协调器。
- **线协议形状**：`seat_released { target_pid, reason:"host_force_release", remaining_players, seats_free }`；`remaining_players` 为释放后在房玩家数（含房主与 AI），`seats_free` 为释放后空余名额；不含 `forfeited_by[]`、不含拉黑字段（强释不是本局判负）。
- **确认框（只读）**：`seat_release_confirmation(lobby, ledger?, requester_pid, target_pid)`：先按 `not_host`、`not_in_lobby`、目标可释放性（不存在/房主/在线/仅剩房主）校验，口径与 `Lobby::force_release_seat` 一致；返回 `target_pid/target_name/target_seat`、恒 `rejoin_token_invalidated=true`、`device_banned=false`、`spectator_session_unaffected=true`、`series_score_preserved{wins,points}?`（账本有该玩家时）、`series_locked=lobby.series_locked`、`can_rejoin_as_new_player=!series_locked`（非锁定可按新玩家重入）、`can_rejoin_as_new_spectator=true`、`invisible_spectator_allowed=series_locked`（同系列赛未结束可按普通观战入口隐身观战，R214）、`same_device_spectators[{sid,name,online}]`（同 `device_id` 的全部观众席位，含掉线占位）、`requires_same_device_ack=!same_device_spectators.is_empty()`。
- **执行与串行裁决**：`release_reserved_seat(lobby, requester_pid, target_pid, ack_same_device_spectator, now_ms, rejoin?, ledger?)` 委托 `Lobby::force_release_seat`。错误映射：`NotHost`→`not_host`；`NotInLobby`→`not_in_lobby`；`SeatNotReleasable{reason}`：`target_online`→`SeatReleaseBlock::TargetOnline`（重连先成功，R215 串行拒绝且不改状态）、`would_leave_only_host`→`WouldLeaveOnlyHost`（R176）、其余（目标不存在/为房主/席位不满足）→`SeatNotReleasable`；`SameDeviceAckRequired`→`same_device_ack_required`（未勾选时不释放、不改观众会话）。`code()` 返回线协议错误码、`block()` 返回 `seat_not_releasable.reason`。
- **成功结果**：`SeatReleaseOutcome { message, countdown_cancelled, countdown_rearmed_start_at_ms, start_gate, rejoin_token_revoked, series_choice_prompt, audit_event, events }`。`message` 由 `LobbyEvent::SeatReleased` 映射；`rejoin` 注入时撤销 `RejoinSeat::Player{pid}` 原令牌（`Some(bool)`，未注入为 `None`）；`ledger` 注入且目标在名册内时调用 `set_withdrawn(pid, true)`（保留 `wins/points`、失去冠军资格），随后 `last_choice_prompt()` 为 `Some(pid)` 表示强释后只剩 1 名有冠军资格真人，调用方立即发 `series_last_choice_req`（唯一有资格者为 AI 时账本自行结算，不返回）；3 秒倒计时进行中强释时 `LobbyEvent::AutoStartCancelled{SeatReleased}` → `countdown_cancelled=true`，若新名单满足自动开始条件则 `AutoStartCountdown` → `countdown_rearmed_start_at_ms=Some(start_at_ms)`；`start_gate` 取 `Lobby::start_gate()`：`Ready` 或 `Unmet { need_more_players, unready_pids }`（人数不足优先报 `need_more_players`）；审计事件序列化为 `{"type":"seat_force_released","pid":N,"round_no":null}`。
- **当前边界**：不发送/加密消息，不改观战席、黑名单与票据，不管理隐身观战会话本身，未给 `SeriesLedger` 增加 `force_released` 展示标记（`SeriesPlayer`/`SeriesStanding` 暂无该字段，留给系列赛摘要落盘轮）；`Lobby::force_release_seat` 仍把目标记入 `standings` 为 `withdrawn=true, force_released=true`（R193/R205 标签数据已具备）。
- **验证**：`cargo test -p snake-net` 179 个通过（`seat_release` 新增 6 个：确认框同设备观众与保留积分/非锁定口径、非房主与对局中拒绝、同设备观众需勾选后成功且观众会话保留、在线/仅剩房主/房主或未知目标拒绝、倒计时取消并重排与门禁、撤销令牌与系列赛 withdrawn/唯一有资格者提示；`messages` 新增 1 个：`seat_released` JSON 形状与往返）；`seat_release.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。

## 2027-01-01 P2 续：对局状态 `state` 与输入校验 `input`/`match_state` 口径

- **范围**：`snake-net` 新增 `match_state` 模块（`state_for_game` / `state_from_snapshot` / `InputGate` / `InputOutcome` / `InputDropReason` / `InputDisconnectReason` / `INPUT_MAX_MESSAGE_BYTES` / `INPUT_SEQ_VIOLATION_LIMIT` / `input_within_size_limit`），并在 `ProtocolMessage` 增加 `input`（`InputMessage { pid, seq, dir }`）与 `state`（`StateMessage`、`StateStatus::{Running, Ended}`、`StateSnake`、`StateInput`）。纯离线。
- **`state` 形状**：`frame, status("running"/"ended"), snakes[{pid, alive, head[2], body[[x,y]], dir, score}], foods[[x,y]], applied_inputs[{pid, dir}]`，坐标统一 `[x, y]`，`head = body[0]`（空身体防御性回退 `[0,0]`）。方案消息表另列 `scores[]`/`alive[]`，方案 §10.1 示例无顶层这些字段，本实现以示例为准（分数与存活在 `snakes[]` 内）；方案示例未列尸体食物/障碍，本实现以可选 `corpse_foods`/`obstacles` 无损扩展，为空时不序列化（`skip_serializing_if`），无尸体/无障碍时 JSON 与示例逐字段一致。`applied_inputs` 取 `game.applied_inputs` 中 `frame == snap.frame` 的最近一条记录。
- **`input` 校验顺序**（`InputGate::on_input`）：① 观众 → `Disconnect(spectator_input)`；② 未运行（未开局或 `snap.ended` 后）→ `Dropped(not_running)`；③ `pid` 不在本局名册 → `Disconnect(unknown_player)`；④ 已死亡（由 `sync_snapshot` 刷新）→ `PlayerDead{pid}`（错误码 `player_dead`，不打断连接、不消耗/比较 `seq`、不计违规）；⑤ `seq <= last_seq` → 违规计数 +1，满 5 次 → `Disconnect(seq_violation_limit)`，未满 → `Dropped(seq_regression)`；⑥ 本帧已接受过该玩家输入 → `Dropped(same_frame_duplicate)`（同帧只取第一条）；⑦ 与当前方向 180° 相反 → `Dropped(opposite_direction)`（不记 `last_seq`、不占同帧名额）；⑧ 否则 `Accepted{pid, dir}` 并更新 `last_seq` 与同帧标记。
- **方向与状态口径**：当前方向以服务端快照（`sync_snapshot` 写入 `snap.snakes[..].dir`）为准，帧号前进时解除“同帧已接受”标记；`begin_match(&[(pid, dir)])` 清空上一局名册、`seq`、违规计数与帧号并置 `running=true`；`end_match()` 幂等置 `running=false`；`sync_snapshot` 以 `ended` 同步 `running`，新出现的 pid 自动补登记。
- **大小上限**：`INPUT_MAX_MESSAGE_BYTES = 4096`（§10.2 第 3 条），提供 `input_within_size_limit(bytes)` 供分帧前判定，超限由传输层断开本连接（本模块不做断开动作）。
- **当前边界**：不发送/加密消息、不推进 tick、不做实际断开与分帧、不处理 AI 输入与 `decide`；`state` 未含 `pending_corpses` 等非线协议字段。
- **验证**：`cargo test -p snake-net` 186 个通过（`match_state` 新增 6 个：示例形状与往返、结束状态与扩展字段/空身体回退、同帧只取第一条与快照方向决定反向丢弃、`seq` 回退计数满 5 断开与 4 KB 边界、死亡玩家 `player_dead` 不断开且不计违规、观众/未知 pid 断开与未开局/结束丢弃及 `begin_match` 重置；`messages` 新增 1 个：`input`/`state` JSON 形状与往返）；`match_state.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。

## 2027-01-01 P2 续：系列赛唯一有资格者选择流程 `series_choice` 口径

- **范围**：`snake-net` 新增 `series_choice` 模块（`SeriesChoiceGate` / `ChoiceResolution` / `PendingChoice` / `SeriesChoiceError` / `SeriesChoiceEvent` / `LastChoiceAuto` / `series_finished_message` / `request_event` / `LAST_CHOICE_TIMEOUT_MS=30000` / `LAST_CHOICE_OPTIONS`），并在 `ProtocolMessage` 增加 `series_last_choice_req`、`series_last_choice`、`series_last_choice_result`、`series_finished`。纯离线。
- **线协议形状**：`series_last_choice_req { series_id, target_pid, options:["finish_now","continue"], deadline_ms: now+30000 }`（H→该玩家，仅等待大厅）；`series_last_choice { series_id, choice }`（C→H，仅该唯一有资格者）；`series_last_choice_result { series_id, target_pid, choice }`（`continue` 后广播；方案未定义字段，取最小必要集）；`series_finished { series_id, series_status, series_complete, series_winner }`（`series_status` 沿用既有 `SeriesStatus::Completed`，即方案文字中的 `"normal"`，与 `end.series_status` 口径一致）。
- **触发与重弹**：`request(lobby, ledger, now_ms)` 仅当 `lobby.phase=lobby` 且 `SeriesLedger::last_choice_prompt()` 为 `Some(pid)`（active、竞技模式、已打≥1 局、唯一未 withdrawn 且非 AI）时发出；同一目标同一 `series_id` 弹窗进行中重复调用返回 `None` 不重置截止时间；`continue` 后弹窗清空，之后每局结算/每次回到等待大厅/强释保留席位后由调用方再次 `request` 会以新 30 秒截止时间重新弹窗（Q5 A）；唯一有资格者为 AI 时账本已 `settle_solo_ai` 结算，不弹窗，调用方用 `series_finished_message(&ledger)` 生成 `series_finished` 广播。
- **答复判定**：`not_in_lobby`（非等待大厅）→ 弹窗已到期则先按超时结算并回 `vote_closed`（只结算一次）→ 无弹窗时：唯一有资格者或已通过 `finish_now` 夺冠者回 `vote_closed`，其余 `forbidden` → 弹窗目标非发送者：唯一有资格者 `vote_closed` 其余 `forbidden` → `series_id` 与弹窗/账本不一致 `vote_closed` → 账本 `apply_last_choice` 失败 `vote_closed` 并清弹窗 → 成功。
- **结果**：`finish_now`：账本 `termination_reason=finish_now`、`series_winner=pid`、`status=completed`，广播 `series_finished`，`series_locked_after=false`；`continue`：账本保持 active，广播 `series_last_choice_result`，`series_locked_after=true`。`ChoiceResolution` 含 `broadcasts/error/events/timed_out/series_finished/series_locked_after`。
- **超时与房主例外**：`tick`（及 `on_last_choice` 的到期前置检查）在 `now_ms >= deadline_ms` 自动 `finish_now` 并广播 `series_finished`，事件 `series_last_choice_timeout { auto:"finish_now", target_is_host }`；非房主目标掉线不暂停计时仍 30 秒自动夺冠（v5.4 Q1 A）；目标为掉线房主（`pid=1` 且 `lobby.players[host].online=false`）时不弹窗、不启动计时，已启动的弹窗到期时取消（`paused_for_host=true`）且不自动夺冠，房主重连后再次 `request` 重新计时（v5.3 Q7 B，房主掉线超时优先）。
- **事件**：`SeriesChoiceEvent` 带 `type` 标签：`series_last_choice_request { series_id, target_pid, deadline_ms }`、`series_last_choice { series_id, pid, choice }`、`series_last_choice_result { series_id, target_pid, choice }`、`series_last_choice_timeout { auto, target_is_host }`、`series_finished { series_id, series_status, series_complete, series_winner }`。
- **当前边界**：不发送/加密消息、不管理计时器（调用方按 tick 调 `tick`）、不改 `Lobby` 的 `series_locked`/`series_active`/席位（只给 `series_locked_after` 建议）、不推进单局结算、不写系列赛摘要独立字段（摘要只体现为 `termination_reason=finish_now` 与 `series_winner`）。
- **验证**：`cargo test -p snake-net` 193 个通过（`series_choice` 新增 6 个：请求条件/不重置截止/AI 唯一/事件形状、`continue` 与重弹及 `forbidden`/`vote_closed`、`finish_now` 广播与解锁、非房主掉线超时夺冠、掉线房主暂停与重连重计及再次掉线取消、超时后迟到消息只结算一次并回 `vote_closed` 及 `not_in_lobby`；`messages` 新增 1 个：四类消息 JSON 形状与往返）；`series_choice.rs`/`messages.rs`/`lib.rs` 无 clippy 告警。

## 2027-01-01 P2 续：等待大厅倒计时冻结/恢复与 `auto_start_*` 广播接线 `lobby_countdown` 口径

- **范围**：`snake-net` 新增 `lobby_countdown` 模块（`lobby_event_to_message` / `countdown_messages` / `host_open_skip_dialog` / `host_close_skip_dialog` / `handle_auto_start_skip` / `is_host_cancel_reason` / `is_host_disconnected_pause`），`ProtocolMessage` 增加 `auto_start_countdown`、`auto_start_cancelled`、`auto_start_paused`、`auto_start_resumed`、`auto_start_skip`，`Lobby` 倒计时扩展暂停态与新增 `HostUnavailable` 错误。纯离线。
- **线协议形状**（§10.1，v6.4 扩展）：`auto_start_countdown { seconds:3, start_at_ms }`；`auto_start_cancelled { reason }`（沿用 `AutoStartCancelReason` 蛇形命名）；`auto_start_paused { reason:"host_disconnected"|"host_confirm_dialog", remaining_ms }`；`auto_start_resumed { remaining_ms }`；`auto_start_skip { reason:"host_skip_countdown" }`（C→H，仅房主）。
- **暂停/恢复规则**：`Countdown { start_at_ms, paused: Option<CountdownPause { reason, remaining_ms }> }`；暂停期间 `tick` 不到期也不取消；`host_close_confirm_dialog` 把 `start_at_ms` 重置为 `now_ms + remaining_ms` 并广播 `AutoStartResumed { remaining_ms }`；重复打开/关闭弹窗幂等返回空事件；`cancel_countdown` 清空暂停态；仅房主可打开/关闭弹窗（`not_host`），非等待大厅 `not_in_lobby`，无倒计时 `not_in_countdown`；确认弹窗暂停不触发 `host_unavailable`。
- **房主掉线冻结（R188/R201）**：倒计时期间 `player_disconnected(1, now)` 计算 `remaining_ms = start_at_ms - now` 并冻结为 `HostDisconnected`，广播 `AutoStartPaused`；`host_frozen()` 为真期间 `join_human`/`join_spectator`/`spectator_reconnected`/`spectator_disconnected`/`switch_spectator_to_player` 返回 `HostUnavailable("host_unavailable")`（不改状态）；`player_reconnected(1, now)` 以剩余毫秒恢复并广播 `AutoStartResumed`；`maybe_arm_countdown` 要求房主在线，故房主离线期间成员重连/变化不会重排倒计时，房主重连后再按门禁重新起算；冻结期间在线成员掉线仍按既有规则取消倒计时（并清空暂停态）；无倒计时时房主掉线不产生事件。
- **立即开始（R179）**：`handle_auto_start_skip` 校验消息 `reason=HostSkipCountdown` 后调用 `Lobby::auto_start_skip(actor)`：非房主 `not_host`、非等待大厅 `not_in_lobby`、不在倒计时 `not_in_countdown`、门禁已变化 `start_requirements_unmet`（倒计时保留不改）、成功返回 `StartMatch { started_by: HostInstantStart }` 并清除倒计时。
- **当前边界**：不发送/加密消息、不管理房主掉线超时计时器（超时后由上层按房主掉线规则销毁/结算）、不构造 `start` 消息本体（`round_flow::build_start` 负责）、不处理界面弹层；等待大厅其余广播消息（`ready`/`members_updated`/`member_switched`/`invite_*`/`ai_*`/`join_rejected`/`error`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce` 等）尚未定义。
- **验证**：`cargo test -p snake-net` 200 个通过（`lobby_countdown` 新增 6 个：事件→线协议映射顺序与 JSON 形状/往返及原因分类、确认弹窗暂停/幂等/冻结 tick/关闭恢复/到点自动开始/错误与取消、房主掉线冻结与重连恢复及冻结期加入被拒、冻结期观众重连与转玩家被拒及恢复后开赛、房主冻结后成员掉线取消且房主离线阻止重排、`auto_start_skip` 错误与成功立即开始；`messages` 新增 1 个：五类消息 JSON 形状与往返）；`lobby_countdown.rs`/`messages.rs`/`seat_release.rs`/`lib.rs` 无 clippy 告警（`lobby.rs` 保持既有 6 条）。

## 2027-01-01 P2 续：等待大厅成员指令与名册广播接线 `lobby_ops` 口径

- **范围**：`snake-net` 新增 `lobby_ops` 模块（`handle_ready`/`handle_ai_add`/`handle_ai_remove`/`handle_ai_change_difficulty`/`members_updated_message`/`member_switched_message`/`roster_broadcasts`/`lobby_broadcasts`/`is_roster_event`/`AiAddOutcome`），`ProtocolMessage` 增加 `ready`、`members_updated`、`member_switched`、`ai_add`、`ai_remove`、`ai_change_difficulty`，`Lobby` 新增 `add_ai_batch`（并抽出 `insert_ai` 供 `add_ai` 复用）。纯离线。
- **线协议形状**：`ready { pid, ready }`；`members_updated { players[WelcomePlayer], spectators[WelcomeSpectator], round_no, series_locked }`（方案未定义字段，取最小必要集并复用 `welcome` 名册槽位）；`member_switched { sid, new_pid, name, at_round_no }`（`at_round_no = lobby.round_no + 1`，当前在等待大厅取下一局局号）；`ai_add { count, difficulties:["easy"|"normal"|"hard"] }`（方案 `count + 每个 AI 各自 difficulty` 合并为 `count` 与 `difficulties[]`，`count` 必须等于长度且 1~3）；`ai_remove { pid }`；`ai_change_difficulty { pid, new_difficulty }`。
- **`ready`**：`handle_ready` 委托 `Lobby::set_ready`（非等待大厅 `not_in_lobby`、房主 `host_cannot_ready`、未知玩家 `player_not_found`、掉线/非在座真人 `player_not_online`）；成功后事件 `[MembersUpdated, AutoStartCancelled(RosterChanged)/AutoStartCountdown…]`。
- **`ai_add` 原子批量**：`Lobby::add_ai_batch` 先整体校验：房主 `not_host` → 等待大厅 `not_in_lobby` → `allow_ai_backfill=false` `ai_disabled_by_host` → 空列表 `invalid_config(ai_add_count_invalid)` → `active_ai_count + 新增 > 3` `ai_limit_reached` → `players.len() + 新增 > max_players` `room_full`；全部通过才逐个 `insert_ai`（优先恢复当前系列赛内同难度同序号 withdrawn AI，否则新建 `AI-<难度>-<序号>`），只产生一次 `MembersUpdated` + 一次 `cancel_countdown_and_reevaluate(AiRosterChanged)`。`handle_ai_add` 额外要求 `count == difficulties.len()` 且 `count != 0`，否则 `invalid_config{detail:"ai_add_count_invalid"}`，`len > 3` 先于批量校验返回 `ai_limit_reached`。
- **`ai_remove` / `ai_change_difficulty`**：直接委托 `Lobby::remove_ai` / `change_ai_difficulty`（`not_host`/`not_in_lobby`/`not_ai`/`ai_disabled_by_host`/`ai_limit_reached`/`room_full` 沿用 Lobby 口径）；修改难度视为新 AI：旧 AI 标 withdrawn 保留积分与原难度/序号，新 AI 新 pid、积分 0、按新难度取最小可用序号。
- **广播组装**：`members_updated_message` 取 `Lobby` 当前名册快照（`lobby.players`/`lobby.spectators` 映射 `WelcomePlayer`/`WelcomeSpectator`，附 `round_no`/`series_locked`）；`member_switched_message` 只映 `LobbyEvent::MemberSwitched`；`roster_broadcasts` 只输出名册消息：按事件顺序输出 `member_switched`，并在首个名册类事件（`MemberJoined`/`MembersUpdated`/`SpectatorJoined`/`SpectatorLeft`/`MemberSwitched`）处输出**一条** `members_updated` 最终快照；`lobby_broadcasts` 额外把 `AutoStart*` 事件按原位映射为倒计时消息，保持“成员变化在前、倒计时取消/重排在后”。空事件/无关事件不产生广播。
- **当前边界**：不发送/加密消息；不做 PSK/票据/PoP 校验（`switch_role` 由 `session`/上层负责）；`invite_*`/`join_rejected`/`error`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`/`decide` 等消息尚未定义。
- **验证**：`cargo test -p snake-net` 207 个通过（`lobby_ops` 新增 6 个：`ready` 名册刷新与倒计时顺序及错误、`ai_add` 原子校验/错误优先级/广播与对局中拒绝、系列赛恢复 withdrawn AI 与批量编号、`ai_remove`/`ai_change_difficulty` 新 pid/withdrawn/错误/倒计时重排/对局中拒绝、观众转玩家 `member_switched` 与名册快照、空/无关事件与多事件合并及预留/掉线快照字段；`messages` 新增 1 个：六类消息 JSON 形状与往返）；`lobby_ops.rs`/`messages.rs`/`lib.rs` 无 clippy 告警（`lobby.rs` 保持既有 6 条）。

## 2027-01-01 P2 续：邀请请求/签发流程接线 `invite_flow` 口径

- **范围**：`snake-net` 新增 `invite_flow` 模块（`check_invite_request`/`handle_invite_request`/`handle_invite_request_for`/`invite_issued_from`/`invite_issued_message`/`InviteRequestError`），`ProtocolMessage` 增加 `invite_request`、`invite_issued`、`error`（`ErrorMessage`），并导出 `InviteCodeKind`/`InviteTicketUses`/`InviteRequest`/`InviteIssued`/`ErrorMessage`。纯离线，无网络 IO、无时钟。
- **线协议形状**：`invite_request { kind: "player"|"spectator" }`（C→H）；`invite_issued { code_kind: "room_code"|"spectator_code", code6, psk, role, visibility, short_ticket, ticket_uses: 1|"reusable", oneclick_url, pw_enc?, expires_at }`（H→请求者；`InviteTicketUses` 手写 Serialize/Deserialize：`One` ↔ JSON `1`，`Reusable` ↔ JSON `"reusable"`，其他值报错；`pw_enc` 为空时不序列化）；`error { code, msg, retry_after_ms? }`（H→C，`retry_after_ms` 为空时不序列化）。
- **判定顺序**：`check_invite_request` 只读校验，顺序固定为 ① 非成员 `not_permitted` → ② 隐藏房非房主 `hidden_root_only` → ③ 非房主且 `allow_member_invite=false` `invite_disabled_by_host` → ④ 对局中（`Lobby.phase == Playing`）：`kind=player` 对任何请求者（含房主）`game_in_progress`，`kind=spectator` 非房主 `host_only_in_game`、房主但 `allow_midgame_spectate=false` `spectate_disabled` → ⑤ 席位：玩家 `players.len() >= max_players` `room_full`、观战 `spectators.len() >= max_spectators` `spectator_full`。前序失败均不写频控表。
- **频控口径**：频控与记账沿用已提交的 `RoomAdmission::issue_invite`：按 `requester.member_key` 每 5 秒最多 1 次成功签发（玩家/观战合并计数；房主 `requester.is_host=true` 豁免频控，不检查也不写入 5 秒窗口，见方案 §10.1 Q10 C），窗内返回 `AdmissionError::InviteRateLimited { retry_after_ms }` 映射为 `InviteRequestError::InviteRateLimited`，不签发不占额度；`handle_invite_request_for` 先由 `RoomSession::requester_for(&AuthenticatedIdentity)` 取得 `InviteRequester`。
- **签发内容**：`invite_issued_from(&IssuedInvite, psk, visibility)`：`code_kind` 由 `issued.role()` 决定（`Spectator` → `spectator_code`，否则 `room_code`）；`ticket_uses` 由 `issued.reusable()` 决定（观战 `Reusable`、玩家 `One`）；`oneclick_url = issued.link`、`short_ticket = issued.short_ticket`、`code6 = issued.code6()`、`expires_at = issued.expires_at_ms()`（`now_ms + invite_ticket_ttl_sec × 1000`，默认 600 秒）；`psk` 由调用方传入；`pw_enc` 本层不生成恒为 `None`。
- **错误映射**：`InviteRequestError::code()` 产出 `not_permitted`/`hidden_root_only`/`invite_disabled_by_host`/`game_in_progress`/`host_only_in_game`/`spectate_disabled`/`spectator_full`/`room_full`/`invite_rate_limited`/`invite_rejected`；`to_error_message()` 生成中文 `msg` 与可选 `retry_after_ms`；`to_protocol_message()` 包装为 `ProtocolMessage::Error`；`Admission(AdmissionError)` 为签发阶段其他准入错误的兜底回退（`invite_rejected`）。
- **当前边界**：不发送/加密消息、不生成口令密文（`pw_enc`）与二维码、不做 PSK/票据校验（加入与隐藏房转职消耗由 `session`/`RoomAdmission` 负责）；`join_rejected`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`/`switch_role`/`decide` 等消息仍未定义，另各模块错误到 `ErrorMessage` 尚未统一映射（当前仅邀请请求错误接入）。
- **验证**：`cargo test -p snake-net` 213 个通过（`invite_flow` 新增 5 个：房主/成员签发玩家与观战邀请的码型/票据次数/链接/TTL/`pw_enc=None`/非房主成员窗口内限流与恢复/房主连续签发不受限/成员独立额度/JSON 往返、隐藏房与关闭成员邀请错误及房主豁免、对局中规则与席位腾出后成功、大厅席位上限与频控（房主豁免与非房主成员独立额度）及错误 JSON 形状、全部错误码/文案/`retry_after_ms`/`ProtocolMessage::Error` 往返与回退分支；`messages` 新增 1 个：三类消息 JSON 形状与往返）；`invite_flow.rs`/`messages.rs`/`lib.rs` 无 clippy 告警（`snake-net` 保持既有 22 条：chat_room 4、crypto 1、device 2、game 4、guards 3、handshake 2、lobby 6）。

## 2027-01-01 P2 续：掉线裁决 `decide` 上行接线 `decide_flow` 口径

- **范围**：`snake-net` 新增 `decide_flow` 模块（`handle_decide`/`vote_event_to_message`/`pause_event_to_message`/`pause_events_to_messages`/`vote_error_message`、常量 `DECIDE_FORBIDDEN_CODE`/`DECIDE_FORBIDDEN_MSG`），`ProtocolMessage` 增加 `decide`（`DecideMessage { choice, target_pid, vote_round }`），并修正 `PauseCoordinator` 的 `paused.who` 口径。纯离线，无网络 IO、无时钟。
- **线协议形状**：`decide { choice: "forfeit"|"keep_waiting", target_pid, vote_round }`（真人玩家→H，含已死亡真人；AI 不发、房主掉线不适用 `decide`）。投票人身份由连接层已认证的玩家席位确定（`handle_decide` 的 `voter_pid: Option<u8>`），不写入消息体，防伪造他人投票；`choice` 复用 `VoteChoice`，非法值反序列化失败。
- **事件→消息映射**：`PauseEvent::Vote(VoteStart|VoteEligibleUpdate|VoteResult)` → 同名 `ProtocolMessage` 变体，`PauseEvent::Paused` → `ProtocolMessage::Paused`，`PauseEvent::Resumed` → `ProtocolMessage::Resumed`；`pause_events_to_messages` 严格保持 `PauseCoordinator` 返回顺序（投票事件在前、`paused`/`resumed` 收尾）。
- **`handle_decide`**：`voter_pid=None`（观众/未知连接）直接回 `error{code="forbidden", msg="仅真人玩家可参与掉线裁决投票"}` 且不触碰投票状态；`Some(pid)` 委托 `PauseCoordinator::decide(target_pid, pid, vote_round, choice, now_wall, frame)`，成功返回应广播消息（普通非关闭票或未触发任何广播时为空 Vec；判负关闭最后事项末尾 `resumed{frame}`；仍有其他 pending 末尾为更新后的 `paused`）；失败返回 `ErrorMessage`。是否 `eligible` 完全由 `VoteBoard` 判定（掉线目标自身、pending 中其他掉线者、AI、非在线真人都不在 `eligible`，命中 `NotEligible` → `forbidden`）。
- **`VoteError` → 错误码**：`NotPending`/`VoteClosed` → `vote_closed`（“投票已结束或尚未开始”）；`AlreadyVoted` → `already_voted`（“本轮已投过票”）；`VoteCooldown` → `vote_cooldown`（“投票冷却中，请稍候”）；`NotEligible` → `forbidden`（“当前玩家没有投票权”）；`retry_after_ms` 恒为 `None`。冷却期内仅对“即将开启的下一轮”（`vote_round == 当前轮 + 1`）回 `vote_cooldown`，更后轮次回 `vote_closed`；冷却期满但主机尚未 `tick` 开新轮仍回 `vote_closed`；窗口到期未结算回 `vote_closed`。
- **`paused.who` 修正**：`PauseCoordinator::decide` 判负移除目标后若仍有其他 pending，原实现把 `who` 设为刚被判负移除的 `target_pid`；`on_reconnect` 关闭重连者事项后若仍有其他 pending，原实现把 `who` 设为刚恢复的 `pid`。现两者均改为取 `board.pending_targets()` 的首个目标（`build_paused` 的 `deadline_ms` 也因此对齐到 `who` 的截止时间）；`tick`/`on_disconnect` 原本已使用 pending 目标，行为不变。
- **当前边界**：不发送/加密消息、不执行 `player_forfeit`/`end` 结算、不维护 `paused.pending[]` 之外的对局状态、不推进计时（`PauseCoordinator::tick` 仍由调用方按帧驱动）；`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`/`switch_role` 等消息仍未定义，各模块错误到 `ErrorMessage` 尚未统一映射（当前覆盖邀请请求与 `decide`）。
- **验证**：`cargo test -p snake-net` 220 个通过（`decide_flow` 新增 6 个：五类事件→消息顺序/JSON 形状/往返、`forfeit` 严格过半判负并 `resumed`、`keep_waiting` 全员投完进冷却/期满自动第 2 轮/再判负恢复、全部错误码与冷却/未 tick/窗口到期边界、已死亡真人与死亡房主可投且 AI 不进 `eligible`、双 pending 逐个裁决 `vote_result`+`paused` 更新且 `who` 指向剩余目标最终清空 `resumed`；`messages` 新增 1 个：`decide` JSON 形状与往返/非法 choice 拒绝）；`decide_flow.rs`/`messages.rs`/`pause.rs`/`lib.rs` 无 clippy 告警，`decide_flow.rs`/`pause.rs` rustfmt 0 diff（`messages.rs`/`lib.rs` 为既有未格式化文件，保持手改不整文件格式化）。

## 2027-01-01 P2 续：观众转玩家 `switch_role` 上行接线 `switch_flow` 口径

- **范围**：`snake-net` 新增 `switch_flow` 模块（`precheck_switch_role`/`handle_switch_role`/`switch_rejected_message`/`SwitchOutcome`/`SwitchRoleError`/`SWITCH_UNSUPPORTED_CODE`），`ProtocolMessage` 增加 `switch_role`（`SwitchRoleMessage { proto, role, psk_proof, invite_ticket?, client_ver }`）与 `switch_rejected`（`SwitchRejected { reason: SwitchRejectReason }`）；`SwitchRejectReason` 增加 `BadPsk`、`HostUnavailable` 并补 `code()`/`message_text()`。纯离线，无网络 IO、无时钟。
- **线协议形状**：`switch_role` C→H：`proto`（=3）、`role`（固定 `"player"`）、`psk_proof`、`client_ver`，`invite_ticket` 仅隐藏房携带（`None` 时省略字段）；`switch_rejected` H→本人：`{"type":"switch_rejected","reason":"..."}`，`reason` 取值 `bad_psk`/`room_full`/`invite_required`/`invite_used`/`not_in_lobby`/`series_locked`/`role_not_spectator`/`role_already_active`/`host_unavailable`。
- **校验顺序**：`msg.role != Player` → `error{code:"not_supported", msg="switch_role 仅支持 role=player"}`；连接非观众或本房无该设备观战席 → `role_not_spectator`；同设备在本房持任一人类玩家席位/身份 → `role_already_active`（不退出观战席、不消耗票据）；`psk_ok=false` → `bad_psk`（不动席位与票据，可重试）；其余由 `RoomSession::switch_spectator_to_player` 依次判定 `not_in_lobby` → `host_unavailable` → `series_locked` → `room_full` → 隐藏房票据 `invite_required`/`invite_used`（成功后消耗）。
- **口令口径**：`switch_flow` 不计算也不解析 `psk_proof`，由连接层按当前口令复核后传入 `psk_ok`（R181 沿用已认证连接，不重发 `auth_challenge`/`pop_sig`）；`bad_psk` 属于连接层复核结论，`RoomSession::switch_spectator_to_player` 本身不返回该值。
- **成功输出**：`SwitchOutcome { broadcasts, welcome }`；`broadcasts = lobby_ops::lobby_broadcasts(session.lobby(), &grant.events)`：`member_switched { sid, new_pid, name, at_round_no = round_no+1 }` → 一条 `members_updated` 最终名册快照，3 秒倒计时期间转职还带 `auto_start_cancelled(reason="member_switched")` 与按新名单重排的 `auto_start_countdown`；`welcome = WelcomeMessage::for_switch_grant`（新 `pid`、玩家身份、新 `rejoin_token`，原观战令牌由会话层作废）。
- **顺带修正**：`RoomSession::switch_spectator_to_player` 在阶段检查后补 `lobby.host_frozen()` → `SwitchRejectReason::HostUnavailable`，`map_lobby_switch_error` 增 `LobbyError::HostUnavailable => HostUnavailable`（此前落到兜底 `_ => RoleNotSpectator`，与 R201 规定的 `host_unavailable` 不符）。
- **当前边界**：不发送/加密消息、不计算/校验 `psk_proof`、不重新认证连接、不做 `unban`/`kick`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`。
- **验证**：`cargo test -p snake-net` 227 个通过（`switch_flow` 新增 6 个：私人房无票转职及 `member_switched`→`members_updated` 顺序/名册/`welcome`、隐藏房无票 `invite_required`→签发玩家票据成功并消耗→另一观众复用 `invite_used`、`bad_psk` 保留观战席与票据可重试、同设备玩家身份优先于口令与票据、对局中/系列赛锁定/席位已满/房主冻结 `host_unavailable`（含会话层直返）、`role` 字段非法 `not_supported`/未入房设备与玩家连接 `role_not_spectator`/全部原因码与线消息 JSON 往返；`messages` 新增 1 个：`switch_role`/`switch_rejected` JSON 形状与往返）；`switch_flow.rs`/`session.rs` rustfmt 0 diff，`switch_flow.rs`/`messages.rs`/`session.rs`/`lib.rs` 无新增 clippy 告警（既有告警仍分布在 `snake-core/game.rs` 与 `snake-net` 的 chat_room/crypto/device/guards/handshake/lobby）。

## 2027-01-01 P2 续：邀请频控房主豁免口径

- **口径来源**：需求方案 §10.1 `invite_request` 规定“房主不受限”；`admission` / `invite_flow` 按此执行：房主（`requester.is_host=true`）签发邀请时不检查也不写入 5 秒频控窗口，同一时刻可连续签发玩家与观战邀请；非房主成员仍按 `member_key` 每 5 秒最多 1 次成功签发（玩家/观战合并计数），窗内返回 `InviteRateLimited{retry_after_ms}`，权限/阶段/席位失败不占额度。
- **验证**：`cargo test -p snake-net` 227 个通过（`admission` 频控测试补充房主连续签发成功且同 `member_key` 的非房主成员仍受限；`invite_flow` 补充房主 +1ms 请求观战直接成功、隐藏房房主连续签发、房主连续签发不受限而非房主成员换 `kind` 仍 `invite_rate_limited{retry_after_ms:4999}`）。

## 2027-01-01 P2 续：局域网大厅发现 `lobby_query` / `lobby_announce` 口径

- **范围**：`snake-net` 新增 `lobby_discover` 模块（`LobbySummary`/`LobbyAnnounce`/`LobbyQuery`/`LobbySummaryParams`/`LobbyAnnouncer`/`LobbyDirectory`/`DiscoverError` 及 `build_lobby_summary`、`sign_lobby_announce`、`verify_lobby_announce`、`answer_lobby_query`、`lobby_summary_signing_bytes`），`ProtocolMessage` 增加 `lobby_query`、`lobby_announce`。纯离线，无网络 IO、无时钟。
- **摘要形状**：schema `snake-lobby-summary/1`，字段 `room_id, room_name, host_name, network_mode(auto/lan/hotspot/hotspot_mixed/relay_only), visibility, allow_hotspot_mixed, players, max_players, spectators, max_spectators, board_w, board_h, tick_ms, requires_psk`；公开摘要不含口令、6 位房间号/观战码与私钥；`LobbyQuery {}` 序列化为 `{"type":"lobby_query"}`，`LobbyAnnounce` 携带 `summary` + `sig_algo` + `signer_pubkey` + `signature`。
- **大厅可见性**：只有公开且非热点混合的普通房间可构建摘要、签发与应答 `lobby_query`；私人/隐藏房 `build_lobby_summary` 返回 `NotPublic`、`answer_lobby_query` 返回 `Ok(None)`；热点混合房返回 `HotspotMixedExcluded` 且 `answer_lobby_query` 恒 `Ok(None)`（v5.0 Q4 B）；`LobbySummary::validate` 在验签前再次拒绝非公开/热点混合摘要。
- **签名与防伪**：签名原文 `snake-lobby-announce-v1` 后按固定顺序拼接字符串字段（`\0` 分隔）与定长大端整数；`sign_lobby_announce` 按房间套件（`sig_algo`）使用主机对应私钥签名并写入公钥；`verify_lobby_announce` 校验摘要字段、公钥/签名 hex 与签名；监听端 `LobbyDirectory` 按 `room_id` 做 TOFU 固定（首次见到的 `signer_pubkey`/`sig_algo` 变化返回 `HostKeyChanged`），超过 6 秒（`LOBBY_ANNOUNCE_TTL_MS`）未刷新自动过期，`list` 按房间名/`room_id` 排序，`remove` 本地移除。
- **广播节拍**：`LOBBY_DISCOVERY_PORT = 8767`、`LOBBY_ANNOUNCE_INTERVAL_MS = 2000`；`LobbyAnnouncer::is_due` 首次立即到期、`mark_sent` 后每隔 2 秒到期（仅节拍判断，实际 UDP 报文由传输层发送）。
- **当前边界**：房间名、网络模式、棋盘大小、tick、是否需要口令尚未进入 `Lobby`/`RoomConfig`，由调用方通过 `LobbySummaryParams` 注入；不绑定 UDP 端口、不做实际组播/广播收发；不处理 `bye`/`ping`/`pong`。
- **验证**：`cargo test -p snake-net` 235 个通过（`lobby_discover` 新增 8 个：公开摘要字段与 JSON 往返、私人/隐藏/热点混合不广播不应答、双套件签验与篡改拒绝、摘要字段校验、监听目录 TOFU 与过期/移除、非公开/伪造广播拒绝、2 秒节拍、人数与房间名裁剪）。

## 2027-01-01 P2 续：连接保活 `ping`/`pong` 与主动退出 `bye` 口径

- **范围**：`snake-net` 新增 `heartbeat` 模块（`HeartbeatMonitor`、`classify_bye`、`ByeAction`、`ByePolicyError`、`HEARTBEAT_INTERVAL_MS`、`HEARTBEAT_TIMEOUT_MS`），`ProtocolMessage` 增加 `ping`（`Ping { t }`）、`pong`（`Pong { t }`）、`bye`（`Bye { reason }`、`ByeReason`）。纯离线，无网络 IO、无时钟。
- **线协议形状**：`{"type":"ping","t":<u64>}`、`{"type":"pong","t":<u64>}`、`{"type":"bye","reason":"leave_lobby"|"active_quit"|"disconnect"}`；`t` 为发送方单调毫秒时间戳，`pong.t` 原样回显对应 `ping.t`。
- **心跳口径**：`HEARTBEAT_INTERVAL_MS = 1000`，`next_ping` 首次调用立即发送、此后距上次满 1 秒再次到期；`HEARTBEAT_TIMEOUT_MS = 3000`，距最近一次有效接收达到 3 秒整 `is_timeout` 即返回 `true`；`on_pong` 仅当 `t` 在待回显集合中且 `t <= now_ms` 时接受，移除待回显项、刷新存活时刻、计算 `rtt = now_ms - t` 并返回 `Some(rtt)`，重复/未知/未来时间戳返回 `None` 且不刷新存活；`on_ping` 回显同一 `t` 并刷新存活；`note_rx` 将任意已认证报文记为存活；`timeout_remaining_ms` 输出剩余毫秒供界面显示。超时后连接销毁/掉线等待与暂停流程由传输层、`PauseCoordinator` 等调用方执行。
- **`bye` 分类**：`classify_bye(role, is_host, phase, reason)`：`Disconnect` 任意角色/阶段 → `PeerDisconnected`；非房主玩家等待大厅 `LeaveLobby` → `LeaveLobby`；非房主玩家对局中 `ActiveQuit` → `VoluntaryForfeit`（交 `ForfeitCoordinator`，其余玩家继续）；房主 `LeaveLobby`/`ActiveQuit` → `HostMustCloseRoom`（走“结束房间”或“退出并解散房间”的 `room_closing`/`host_disbanded` 流程）；观众 `LeaveLobby`（等待大厅与对局中均可） → `SpectatorLeave`（仅离房不判负，对局中立即释放观战席位）；其余错配返回 `ActiveQuitNotInMatch`/`LeaveLobbyNotInLobby`/`ActiveQuitRequiresPlayer`，各错误带 `code()` 与中文 `message_text()`（离线分类口径，不直接等同线协议 `error`）。
- **当前边界**：纯离线模块，不发送/加密消息、不维护连接集合；不修改 `Lobby`/席位/`ForfeitCoordinator`/`SpectatorExitCoordinator`/`PauseCoordinator` 状态；不处理 `room_closing`/`kicked`；`leave_lobby` 的休闲释放或系列赛保留席位由调用方按大厅规则处理。
- **验证**：`cargo test -p snake-net` 242 个通过（`heartbeat` 新增 6 个：首次立即与每 1 秒节拍、回显与 RTT、3 秒超时边界与任意有效报文续命、重复/未知/未来/迟到 `pong` 处理、`bye` 策略矩阵与错误码、`bye` 线消息往返；`messages` 新增 1 个：`ping`/`pong`/`bye` JSON 形状/往返/非法 shape 拒绝）；`heartbeat.rs` rustfmt 0 diff；`snake-net` clippy 告警保持基线（lib 12 条、lib test 15 条）。
