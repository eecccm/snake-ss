# snake-ss

多端 N 人贪吃蛇联机对战项目，正式名称 **snake-ss**。

- 当前阶段：**P2 联机基础起步**（P1 单机垂直切片可玩：离线人机练习 + 本地录像库/回放/设置 + 三档 AI；P2 已完成 `snake-net` 房间规则校验、设备身份基础与等待大厅状态机，纯离线、无网络 IO）；不接入任何商店 SDK，能力直接内置客户端。
- 需求基线：`docs/贪吃蛇双人联机项目方案.md`（v6.4 + §22–§23，确认结果见 §23.8）
- 发布计划：**Microsoft Store 先发，TapTap 后发；Steam 暂不考虑**（保留归档，后续若恢复则免费）。
- 定价：**全渠道免费**（Steam 后续也免费；默认不含内购）。
- 发布渠道现状：
  - Microsoft Store：个人开发者账号，Windows PC 优先 MSIX，免费，首发渠道。
  - TapTap：Android APK，个人主体，采用免费试玩/预约形式，无版号、无内购、不正式上线。
  - Steam：暂缓，相关文档保留。
- 技术主线：Rust；安全与加密部分采用成熟库/方案；GUI 采用纯 Rust 原生方案（egui / wgpu 自绘）。

## 已确认决策（详见 `docs/decision-log.md`）

- 正式名称：`snake-ss`。
- 首发顺序：Microsoft Store → TapTap；Steam 暂不考虑。
- 定价：全渠道免费，Steam 后续也免费。
- Microsoft Store：个人开发者账号，免费发布。
- TapTap：个人主体，免费试玩/预约形式，不申请版号、不做正式上线、不开放内购。
- Steam（后续如恢复）：Windows 首发，桌面端优先 Steamworks 大厅/P2P，`peerlink` 备用；首期仅 Steam Cloud。
- 源码托管：Gitee 公开仓库 `https://gitee.com/eecccm/snake-ss`。
- GUI 技术栈：纯 Rust 原生 GUI（egui / wgpu），不安装 Node/Tauri。

## 开发环境要求

- Rust 稳定版工具链（MSVC，`x86_64-pc-windows-msvc`），含 `clippy`、`rustfmt` 组件；
- Visual Studio 2022 Build Tools，勾选“使用 C++ 的桌面开发”工作负载（含 MSVC 与 Windows SDK）；
- Windows 10/11 x64；
- 打包 MSIX 时另需 Windows SDK 自带的 `makeappx` / `signtool` / `makepri`（见 `docs/publishing/`）。

## 已实现（P1 单机垂直切片）

- `snake-core`：完整确定性规则核心（N 人 2~8、固定 32×24 出生槽位表与 Fisher–Yates 分配、方向锁、移动/吃食物/碰撞、50/50 尸体食物或障碍且下一 tick 生效、尸体食物只加分不增长、预留格、时间上限、存活结算、`Outcome::Win/Draw`、逐帧快照链 SHA-256、录像导出/校验/任意帧重建）。
- `snake-ai`：简单 / 普通 / 困难三档 AI，逐 AI 独立难度；只读取 `GameView` 公开盘面（不读 `frame_seed`、未来食物、未公开输入）；随机由公开盘面哈希派生，固定局面可复现。
- `snake-gui`（egui 0.31 + wgpu，纯 Rust）：
  - 首页、联机大厅占位页、离线练习设置、对局、结算、录像库、回放、设置；
  - 玩家 vs 1~3 个 AI（每个 AI 单独选难度）；可配棋盘、tick、普通食物数、对局上限；
  - 对局中：玩家 1 号蛇、四条固定高对比配色、分数板、暂停/继续/重开/退出（危险操作二次确认）；
  - 方向操作：棋盘右键按住拖动（鼠标）、触控板双指/滚轮滑动、屏幕虚拟方向键（可切左手）；键盘方向键/WASD 为可选快捷键；仅滑动模式默认隐藏方向键，可从棋盘左/右边缘向内滑动呼出；
  - 四套主题：极简深色 / 明亮浅色 / 跟随系统（默认）/ 游戏感；游戏感主题只改页面装饰，棋盘背景/网格/蛇/食物/障碍固定高对比配色；运行中系统深浅色变化时弹窗询问是否切换；
  - 离线练习自动保存受 `auto_save` 总开关与 `save_offline_practice` 子开关共同控制（默认全开），录像写入 `%APPDATA%\snake-ss\replays\*.json`（可用环境变量 `SNAKE_SS_DATA_DIR` 覆盖目录）；
  - 录像库支持查看详情、完整性校验后回放、进度拖动、0.5x/1x/2x/4x 倍速、重播、删除（二次确认）；回放页隐藏底部导航；
  - 运行时加载 Windows 中文字体（优先 `msyh.ttc` / `simhei.ttf` 等），无网络请求、不含任何商店 SDK。
- `apps/snake-desktop`：统一桌面入口 `snake`（`target\release\snake.exe`）。

### 运行与测试

```powershell
# 运行桌面版（首次编译较久；开发可用 cargo run -p snake-desktop）
cargo run --release -p snake-desktop

# 运行单元测试
cargo test -p snake-core -p snake-ai -p snake-gui -p snake-net
```

> 当前联机大厅为 P1 占位页：不创建房间、不监听端口、不发现局域网、不发起任何网络请求。Android/Web 尚未实现。后续不接入任何商店 SDK（Microsoft Store / TapTap / Steam 均同等处理），相关能力直接内置客户端。

## 已实现（P2 起步：`snake-net` 房间基础层）

- `rules`：PSK（ASCII 0x21–0x7E、6–32 位）、6 位房间号/观战码（排除 `0/O/1/I`）、昵称/房间名（裁剪、禁空白、中文/ASCII 可见标点白名单、昵称禁 `#\d+$` 结尾）、聊天文本规范化（换行转一个空格、去控制字符、≤200 Unicode 码点）、由调用方熵派生的 `CodePair`。
- `device`：`device_id = SHA-256("snake-device-v1" ‖ len ‖ ed25519_pub ‖ len ‖ sm2_pub)` 小写 hex；PoP 原文 `snake-pop-v1 ‖ nonce ‖ role`；跨套件绑定原文 `snake-bind-v1 ‖ device_id ‖ ed25519_pub ‖ sm2_pub`；公钥指纹；TOFU 映射与冲突判定（`device_binding_mismatch` / 需交叉签名 `binding_proof`）。
- `lobby`：等待大厅状态机（时间由调用方传入毫秒）：
  - 房主/玩家/观众入房与同设备同角色限制、重名自动 `#N`、玩家席位上限；观众席位记录在线/离线状态（`online`，掉线保留原席、重连恢复，离线期间仍占用同设备名额）；
  - 就绪与 R158/R159/R167 开局门禁（在线真人+在座 AI ≥2 且至少 1 真人；除房主外全部真人席位持有者必须在线且 ready；离线/保留/已退出均阻塞）；
  - 房主手动开始、倒计时期间“立即开始”（`auto_start_skip`）、3 秒自动倒计时（仅当存在非房主真人且 `auto_start_on_ready=true`；仅房主+AI 永不自动倒数）；
  - 倒计时取消并重排：加入玩家/观众变化/AI 增删改难度/就绪变化/玩家掉线/观众掉线/强释保留席位（携带对应原因）；
  - AI 补位（最多 3 个，命名 `AI-<easy|normal|hard>-<最小可用序号>`，系列赛内移除记 withdrawn 并支持原 pid 恢复，修改难度视为新 AI）；
  - 观众转玩家（等待大厅且未锁系列赛；同设备已持任一玩家席位拒绝；取消倒计时）、房主强制释放保留席位（仅离线/退出保留席位；同设备有活跃观众需 `ack`；释放后仅剩房主拒绝；保留积分榜记录）；
  - 结算后回到等待大厅重置非房主 ready；`LobbyEvent` / `LobbyError` 已按 `type` / `code` 标签序列化。
- `guards` + `handshake`：握手协议与防暴力限流（纯离线、时间注入）：
  - `auth_challenge`（32 字节 nonce 小写 hex、30 秒有效、`sig_algo`）、`hello`（含双公钥、`device_id`、可选 `binding_proof` 等完整字段）与 `join_rejected` 消息结构及 JSON 标签形状；
  - 版本门禁：`proto != 3` 或 `client_ver < 6.4.0` 返回 `version_mismatch`；
  - PoP 验签失败、挑战过期、双公钥缺失/与 `device_id` 不符/当前公钥不匹配一律 `pop_invalid` 并断开，不进入 PSK、不计 PSK 失败；仅累计同 IP 连续 `pop_invalid`（满 10 次触发 5 秒连接层冷却，成功 PoP/认证清零）；
  - TOFU：同当前套件公钥绑不同 `device_id` 拒绝 `device_binding_mismatch`；跨套件同 `device_id` 缺证明 `binding_proof_required`、验签失败 `binding_proof_invalid`；交叉签名通过后双套件公钥都记入可信集合，后续切回无需重复证明；
  - 单连接 PSK 最多 5 次失败：前 4 次退避 1/2/4/8 秒且连接可重试，第 5 次关闭；退避期内重试不累计失败；
  - 设备级 PSK 按 `device_id` 跨连接累计，固定 24 小时周期（首次失败起算），周期内每满 5 次冷却 60→120→240→480→900 秒；周期到期立即清空累计/档位/剩余冷却；认证成功清零；冷却期返回 `psk_rate_limited(retry_after_ms)`；
  - IP 新建连接固定 10 秒全局窗口：每 IP 每窗口 ≤60 条新建、同时未认证 ≤32，超出返回 `connection_rate_limited(retry_after_ms)`（1~5 秒）；
  - 签名算法与 PSK 确认值派生通过 `CryptoVerifier` 与 `psk_verify` 回调注入；真实实现见下方 `crypto`。
- `crypto`：真实密码学实现（RustCrypto / dalek 成熟库，均为 GPL-3.0 兼容宽松许可证）：
  - `DeviceIdentity`：用系统 CSPRNG 同时生成 Ed25519（32 字节私钥种子）与 SM2（32 字节私钥标量）两套长期密钥，公开 Ed25519 32 字节公钥、SM2 未压缩 SEC1 65 字节公钥（`0x04` 开头），输出 64 位 hex `device_id`；支持私钥 hex 导出/恢复；
  - 签名/验签：Ed25519 64 字节签名（`verify_strict` 严格校验）；SM2 64 字节 `r‖s` 签名（默认 DistID `1234567812345678`，符合 GM/T 0003）；
  - 提供 `sign_pop_hex`（PoP 签名）与 `binding_proof`（Ed25519 + SM2 双私钥对同一绑定原文交叉签名）；
  - `RealCryptoVerifier` 直接实现 `CryptoVerifier`，可接入 `Handshake`；
  - PSK 确认值：上下文 `SHA-256("snake-psk-context-v1" ‖ 0 ‖ algo ‖ 0 ‖ role ‖ 0 ‖ nonce(32B) ‖ 0 ‖ device_id_hex)`；标准套件 Argon2id（v19、m=19 MiB、t=2、p=1，salt=上下文，输出 32 字节）；国密套件 HKDF-SM3（salt=上下文，ikm=PSK，info=`snake-psk-sm3-v1`，输出 32 字节）；以 64 位 hex 填 `hello.psk_proof`，恒定时间比对，口令本身不上线；
  - 单元测试覆盖 Ed25519/SM2 签验签与篡改拒绝、私钥 hex 往返与设备标识稳定性、PSK 确认值绑定套件/角色/设备/nonce、真实密码学下 Ed25519 与 SM2 握手认证、错误口令与伪造 PoP 拒绝、跨套件切换的 `binding_proof_required` 与交叉签名后通过。
- `identity`：设备长期身份落盘与自检：
  - 文件：`identity-ed25519.key`、`identity-sm2.key`（各 64 位十六进制私钥一行，仅本机可读）与 `device_identity.json`（schema `snake-device-identity/1`、`device_id`、Ed25519/SM2 公钥 hex 与公钥指纹，不含私钥）；
  - 首次启动生成双密钥并原子写入（同目录临时文件 + `rename`）；Unix 下密钥文件权限 `0600`、新建目录 `0700`；Windows 依赖用户目录 ACL，Android 后续改用系统密钥库；
  - 后续启动读取私钥派生 `device_id` 并校验记录；记录缺失或损坏时自动按私钥重建；记录存在但字段与私钥不一致返回 `RecordMismatch`；
  - 只存在一个私钥文件返回 `PartialIdentity{missing}`，只有记录没有私钥返回 `RecordWithoutKeys`，两者都拒绝自动重新生成身份，避免 `device_id` 悄悄变化导致拉黑名单/`rejoin_token` 绑定失效；
  - 测试覆盖首次生成/重载、缺文件防重建、记录缺失/损坏重建、只有记录拒绝、非法私钥拒绝、记录不一致拒绝、Unix 权限 `0600/0700`。
- `invite`：玩家/观战邀请票据账本（纯离线，时间与熵可注入）：
  - 主机按房间套件私钥签名 `InvitePayload`（schema `snake-invite/1`、`ticket_id`、角色、6 位房间号/观战码、过期时间）；签名原文 `snake-invite-v1\0schema\0ticket_id\0role\0code6\0expires_at_ms(8B 大端)`，标准套件 Ed25519、国密套件 SM2；
  - 有效期 TTL 60~3600 秒（默认 600 秒），`now_ms >= expires_at_ms` 即过期；
  - 玩家票据一次性：`check` 不消耗，真正发出 `welcome` 后 `consume` 才标记已用，口令错等失败尝试不消耗；观战票据有效期内可反复 `consume`；票据角色/码/房间/签名任一不匹配都拒绝；
  - 手动短串 `SNK-S <P|S> <6位码> <短票据> <房间口令>`：短票据 6~8 位 ASCII 字母数字（目前生成为 8 位并排除 `0/O/1/I`）；含口令的短串/签发结果 `Debug` 自动隐藏口令；
  - 一键链接 `snake-ss://invite?ticket=<snkt1:hex(JSON)>&code=<6位码>&role=<P|S>`，解析后与票据载荷交叉核对；**链接暂不带口令密文（`pw_enc` 待房间临时票据密钥接入后补），打开后仍需输入口令确认**，解析时忽略未知查询参数；
  - 测试覆盖双套件签验签与篡改拒绝、短串/链接往返、玩家一次性与观战可复用、角色/码/过期/错误主机密钥拒绝、TTL 与码/口令校验、畸形输入拒绝（共 6 个）。
- `admission`：房间准入与邀请权限（依赖 `invite`，纯离线）：
  - `Visibility` 三态（`public` / `private` / `hidden`）与创建时锁定的 `RoomAdmissionConfig`（房间号、观战码、`allow_member_invite`、`allow_hotspot_mixed`、票据有效期）；校验房间号/观战码合法且互不相同；热点混合房不能设为公开（`MixedRoomCannotBePublic`）；
  - 隐藏房强制签名票据：直接输入房间号/观战码返回 `invite_required`；携有效短票据或 `snkt1:` 令牌可通过，链接省略 6 位码时由票据补全；错码 `bad_code`、已用 `invite_used`、过期/伪造/非本房票据统一拒绝；
  - 公开/私人房：6 位码 + 口令（口令校验在握手/上层完成）或有效邀请票据均可；只有公开房允许大厅卡片进入并省略 6 位码；
  - 邀请权限：隐藏房仅房主；私人/公开房默认在房成员均可，`allow_member_invite=false` 时仅房主；对局中玩家邀请一律不签发，观战邀请仅房主；非成员一律拒绝；每名非房主成员 5 秒最多 1 次邀请（房主豁免；失败/被拒请求不占额度），`retry_after_ms` 给出剩余等待时间；
  - 票据检查不消耗：`verify_join` 仅校验，成功发出 `welcome` 后 `commit_join` 才消耗玩家票据；`verify_switch_to_player` 处理隐藏房观众转玩家所需的一次性玩家票据，普通房无票返回 `Ok(None)`；
  - `AdmissionError::to_join_reject_reason` 映射线协议原因：错码→`bad_code`、已用→`invite_used`、其余无效/过期/缺票→`invite_required`；
  - 测试覆盖配置校验、隐藏房一次性/观战可复用/边界过期、公开与私人码/大厅卡片/邀请、权限矩阵、5 秒频控、隐藏房转职票据（共 7 个）。
- `rejoin`：重连令牌账本（`RejoinBook`，纯离线）：
  - 令牌格式 `rj1:<64 位小写 hex>`，由 32 字节系统 CSPRNG 生成；`issue(seat, device_id)` 绑定席位（`RejoinSeat::Player{pid}` / `Spectator{sid}`）与设备 `device_id`，同席位重签立即作废旧令牌；
  - `resolve(token, device_id)` 仅在令牌存在且设备一致时返回席位；`revoke` / `revoke_token` 作废；`token_for`、`entry`、`len`、`rejoin_token_format_ok` 提供查询/形状校验；房间销毁时丢弃账本即全部 token 失效；
  - `RejoinSeat` 序列化为 `{"role":"player","pid":2}` / `{"role":"spectator","sid":4}`；
  - 测试覆盖签发与设备绑定/错误设备/畸形令牌、同席位重签作废旧令牌、按席位/按令牌作废、多席位独立与 JSON 形状（共 4 个）。
- `messages`：房间线协议消息（`welcome` / `room_config` 与 v6.4 观战恢复消息，纯离线）：
  - `ProtocolMessage` 统一输出带 `type` 标签的 JSON，当前覆盖 `welcome`、`room_config`、`spectator_restored`、`spectator_queued`、`spectator_wait_cancelled`、`chat_ack`、`chat_throttled`、`chat_msg`、`lobby_chat_msg`、`lobby_chat_recent`、`chat_log_full`、`vote_start`、`vote_eligible_update`、`vote_result`；
  - `WelcomeMessage::for_grant` / `for_switch_grant` 从 `Lobby` + `JoinGrant`/`SwitchGrant` + 调用方注入的 `WelcomeContext`（`tick_ms/match_id/seed/board/cipher/config_digest` 与系列赛快照）组装完整欢迎消息：玩家/观众身份、房间阶段与轮次、`players[]`（含 `join_seq/is_ai/ai_difficulty/online/ready/reserved/withdrawn`）、`spectators[]`（含 `online`）、系列赛字段、`rejoin_token`；`into_waiting_next_lobby()` 生成 v6.4 观战等待态（`spectating=false, waiting_next_lobby=true`）；
  - `RoomConfigMessage::from_configs` 输出锁定配置（可见性、加密套件、人数/观战上限、聊天/中途观战/自动开始开关、邀请开关、票据 TTL、45 秒重连窗口、`config_version="6.4.0"`、`config_digest`）；`compute_config_digest` 对大厅配置 + 准入配置 + 口令（仅域分离哈希）计算 `sha256:` 摘要，`RoomSession::config_digest(psk)` 直接复用；
  - `SpectatorRestored`（`reason=rejoin/wait_queue/next_lobby`、`original_sid`、`lobby_backfilled`）、`SpectatorQueued`（`position/token_expires_at/reason=seat_full/waiting_next_lobby?`）、`SpectatorWaitCancelled`（`reason=token_expired/cancelled/left`）已按方案字段名序列化；
  - 限制：本模块只生成消息体，不做发送/广播/传输；对局动态参数与系列赛积分由调用方注入，`release_spectator` 的令牌保留/等待队列状态机尚未实现；测试覆盖 `welcome` 玩家/观战等待态/转职形状、`room_config` 与摘要稳定性/敏感性、三条观战消息 JSON 往返（共 4 个）。
- `chat`：聊天限流与幂等去重（`ChatHub`，纯离线，时间由调用方注入）：
  - `ChatLimiter` 按成员键（建议 `device_id`，使同设备玩家+观众共享）维护：相邻成功消息间隔 >3 秒清零连续计数（恰好 3 秒仍算连续短间隔）；连续短间隔累计到第 3 条时从该条发出时刻起算 3 秒限流期，期间每 0.5 秒最多 1 条，满 3 秒解除并恢复 3 条额度；仅成功广播的消息改变状态，被拒消息不消耗/不清零/不延长；`chat_throttled` 返回 `retry_after_ms/limit_state/burst_count/reset_after_ms`；
  - `ChatDedupe` 按 `(ChatSender, client_msg_id)` 幂等：命中只返回首次原确认并置 `duplicate=true`（同发送者同 id 即使文本不同），不返回规范化文本、不占限流；不同发送者同 id 不冲突；24 小时为软下限，超容量上限时先清过期记录再按 LRU 强制淘汰并累计告警计数 `forced_evictions_total`（对应 `chat_dedupe_evicted`）；
  - 转职 `on_switch_role` 清零连续计数、保留剩余冷却，并把 `Spectator(old_sid)` 最近 24 小时去重记录迁移到 `Player(new_pid)` 命名空间；同设备同身份掉线重连由同一成员键自然保留计数与冷却；
  - `ChatHub::submit` 统一校验 `allow_chat`、`lobby_channel`、阶段（等待大厅仅 `lobby_chat`、对局中仅局内频道）与频道角色（观众→`spectator`/大厅，玩家/房主→`player`/大厅），随后依次做幂等去重、文本规范化（`chat_empty`/`chat_too_long`）与限流，返回 `ChatSubmit { ack, normalized_text: Some(首次)/None(重复) }`；`ProtocolMessage` 新增 `chat_ack`/`chat_throttled` 消息体；
  - 边界：不负责频道可见性投递、大厅 40 条环形缓冲、`lobby_chat_recent` 补发、录像写入与传输层；测试覆盖突发/0.5 秒间隔/3 秒解除、>3 秒清零与恰好 3 秒边界、被拒不占额度与重复返回原确认、发送者作用域去重、24 小时清理与容量 LRU 告警、转职迁移与冷却/计数、开关/阶段/角色校验、`chat_ack`/`chat_throttled` 线协议往返（共 8 个）。
- `chat_room`：聊天频道投递、等待大厅 40 条内存环形缓冲与掉线重连补发（`ChatRoom`，纯离线）：
  - 局内 `chat_msg`：玩家频道投递给所有在线真人玩家（房主用 `Host` 表示）以及全部在线观众；观众频道只投递给在线观众，玩家/房主收不到；`record_in_match_chat=true` 提示调用方写入单局录像事件流；消息含 `msg_id/client_msg_id/from_role/from_id/name/channel/text/ts/frame`；
  - 等待大厅 `lobby_chat_msg`：所有在线在房成员可见；`msg_id` 取 `chat_ack.msg_id`，`msg_seq` 独立递增；主机内存环形缓冲只保留最近 40 条（`LOBBY_CHAT_HISTORY_MAX`），进入对局期间拒绝 `lobby_chat` 但不清空，回等待大厅仍可补发；`record_in_match_chat=false`，不写录像/磁盘；
  - `backfill_lobby_recent(phase, network_reconnect)`：仅等待大厅阶段、`network_reconnect=true`、`allow_chat && lobby_channel` 且缓冲非空时返回 `lobby_chat_recent { msgs, truncated }`；`truncated` 表示累计大厅消息超过 40 条；
  - `JoinGrant` 新增 `network_reconnect: bool`：只有同设备同身份“在座（Active）但因网络掉线离线”后凭原令牌回原席才为 `true`；新加入、主动退出/判负保留席位（Reserved/Withdrawn）后凭令牌回归、观众退出重入均为 `false`；观众席位有效令牌恢复视为网络掉线重连；
  - 幂等重复请求只返回原 `chat_ack(duplicate=true)` 且 `delivery=None`，不重复投递、不入大厅缓冲、不写录像；`ChatRoom::submit` 统一按 `Lobby` 当前阶段与在线成员生成收件人；转职委托 `ChatHub::on_switch_role` 迁移去重与保留冷却；
  - 边界：只生成消息体和收件人身份列表，不做真实网络发送/加密与录像落盘；测试覆盖玩家/观众频道隔离与在线过滤、45 条大厅消息只留最近 40 条且仅掉线重连在等待大厅补发、`lobby_channel=false`/`allow_chat=false` 不缓冲不补发（共 3 个），另有 `session` 1 个重连标识测试与 `messages` 1 个三类新消息 JSON 往返测试。
- `chat_log`：单局聊天录像归档、`chat_log_full` 与 `chat_sha256`（`MatchChatLog`，纯离线）：
  - `MatchChatLog::record_dispatch` / `record_message` 只收录首次成功的局内投递（玩家频道与观众频道），幂等重复（`delivery=None`）与重复 `msg_id` 不入账；等待大厅消息即使传入也一律忽略，绝不进入 `chat[]`、`chat_log_full`、`chat_sha256`；
  - `ChatLogEntry` 保存 `msg_id/client_msg_id/from_role/from_id/name/channel/text/ts/frame`，不含 `device_id` 与双公钥；`full_log()` 输出结算后下发的 `ChatLogFull { messages }`（含观众消息及中途加入前历史，主机逐条收录）；
  - `chat_sha256` 输出 64 位小写 hex：`SHA-256("snake-chat-log/1" || u64be(条数) || 每条固定大端字段与 u32be 长度前缀 UTF-8 字符串)`，与平台/JSON 键序无关；`ChatLogFull::chat_sha256()` 与 `MatchChatLog::chat_sha256()` 使用同一算法，各端可重算比对；`clear()` 用于新一局聊天隔离；
  - `ProtocolMessage` 新增 `chat_log_full` 消息体；边界：只做内存日志/线协议形状与哈希，不写磁盘、不做传输/加密，也未把 `chat[]` 嵌入 P1 离线练习录像文件（P2 新 schema 接续）；测试覆盖大厅与重复不入账/清空隔离、固定哈希向量与字段/顺序敏感性、`chat_log_full` JSON 往返且无设备/公钥字段（共 3 个，含 `messages` 1 个）。
- `spectator_queue`：被提前释放观众的恢复与 FIFO 优先等待队列（`SpectatorQueue`，纯离线）：
  - `release(sid, device_id, name, token_expires_at_ms, now_ms)` 登记被 `release_spectator` 释放的观众，令牌有效到原 `expires_at`；到期边界 `now >= token_expires_at` 即过期；
  - `request_rejoin(sid, device_id, now, phase, allow_midgame_spectate, occupied, max)`：等待大厅或允许中途观战且有名额 → `RestoreNow`（原 `sid`、`reason=rejoin`、`network_reconnect=true`，等待大厅预置 `lobby_backfilled=true`）；已开局且禁中途观战 → `Queued`（`waiting_next_lobby=true`、不占席、等回大厅恢复）；原席满 → `Queued`（`reason=seat_full`、FIFO 位置从 1 起、不占名额）；过期 → `Expired`；换设备/未知 → `Invalid`；
  - `on_slot_freed` 清理过期入队记录（`wait_cancelled(token_expired)`）后按 FIFO 恢复空出的名额（`reason=wait_queue`），对局中禁中途观战时不恢复等待记录；`on_return_lobby` 按 FIFO 自动恢复（`waiting_next_lobby` 记录 `reason=next_lobby`，其余 `wait_queue`），席位仍满的剩余记录清除等待标记转为普通满席排队；
  - `cancel`（主动取消 `cancelled` / 退出 `left`，仅已入队返回 `spectator_wait_cancelled`）、`expire`（待重连未入队记录静默移除）、`forget_device`（同设备以新观众重入时清理旧记录）；恢复时按同设备同身份掉线重连由调用方补发等待大厅最近 40 条；`SpectatorRestored.lobby_backfilled` 在等待大厅预置 `true`，若大厅频道关闭/缓冲为空由调用方回填 `false`；
  - 边界：只做释放记录/等待队列裁决与 `spectator_restored`/`spectator_queued`/`spectator_wait_cancelled` 消息生成，不改大厅成员列表、不做 `RejoinBook`/`RoomSession` 接线、`spectator_left(reason=host_released_disconnected)` 广播与真实传输；测试覆盖空位立即恢复与原 sid/补发标志、满席 FIFO 顺序与空位恢复、禁中途观战等待态与回大厅恢复、过期边界/取消/退出/换设备、同设备清理（共 5 个）。
- `series`：系列赛计分、资格与摘要账本（`SeriesLedger`，纯离线）：
  - `SeriesConfig { mode, target_n, rounds }`：`first_to_n` N=1~7（默认 3）；`fixed_rounds` M=2~9（默认 3）；`casual`/`standalone` 不累计积分/胜场且不生成 `series_summary`；`is_competitive()` 区分是否写摘要；
  - `record_round(RoundInput { match_id, winner, alive, active, forfeited_by })`：`first_to_n` 每局胜者胜场 +1、平局不加；有冠军资格者先达 N 胜即完成并夺冠（`termination_reason=series_completed`）；`fixed_rounds` 胜者 +3 分，平局时仅当时存活者各 +1，全场无存活则所有 `active`（在房且未判负，已 `withdrawn`/移除者即使传入也过滤）各 +1；打满 M 局按总分结算；`RoundInput` 中的未知 pid 拒绝 `UnknownPlayer`，已结束再记局拒绝 `AlreadyFinished`；
  - 资格：`add_player(pid, is_ai)` 真人与 AI 同权；`set_withdrawn(pid, true/false)` 保留积分但暂停冠军资格，回归恢复资格；仅剩 1 名有资格 AI 时无需弹窗直接冠军（`finish_now` 语义）；仅剩 1 名有资格真人时 `last_choice_prompt()` 返回其 pid（需 active 且已打≥1 局），`apply_last_choice(pid, FinishNow|Continue)` 对应 30 秒选择：立即结束夺冠或继续按原条件、下次可再次询问；
  - 终止：`finish_normal(reason)` 按已打局数正常结算（房主掉线 `host_disconnect_forfeit`/`host_lobby_timeout` 等）——0 局 `zero_rounds_all_tied`、无有资格者 `no_qualified_players`、最高分并列 `tied`、仅剩 1 名有资格者直接冠军；`abort(reason)` 用于房主主动结束/解散（`series_status=aborted`、无冠军、`no_champion_reason=series_aborted`、已完成各局与积分保留）；
  - `summary()` 输出可 JSON 序列化的 `SeriesSummary { series_id, series_mode, rounds_played, rounds[], standings[], series_status, series_complete, series_winner, termination_reason, no_champion_reason }`；`should_write_summary()` 仅在 `first_to_n`/`fixed_rounds` 且状态为 Completed/Aborted 时为 `true`；
  - 边界：只维护账本与可序列化摘要，不处理房间席位锁定、开局门禁、`last_choice` 30 秒超时定时器、录像库落盘/清理配额与 `host_local`/`online_peer`/`host_backfill` 保存端标记；测试覆盖配置范围与休闲/独立不累计不写摘要、先胜 N 局与平局不计胜、提前正常结算/同分/退出者排除、固定 M 局胜/平（存活者与全死全员）计分、平局无冠军/0 局/中止、唯一真人选择继续/立即夺冠/回归恢复、AI 唯一直接夺冠、摘要序列化与未知玩家拒绝（共 8 个）。
- `pause`：掉线暂停协调器与中继同意暂停计时冻结（`PauseCoordinator`，纯离线）：
  - 把 `VoteBoard` 接入 `paused` / `resumed` 线协议消息：非主机玩家掉线立即登记等待并在 `on_disconnect` 返回 `paused { reason, who, deadline_ms, frame, pending[] }`（1 项 `disconnect`、多项 `multi_disconnect`；每项含 `target_pid/deadline_ms/vote_round/vote_deadline_ms?/cooldown_until_ms?`）；同时把该掉线者从其他事项进行中的投票轮剔除并重算（`vote_eligible_update` / `vote_result`），自身成为新 pending 事项；重复掉线返回空；
  - `on_reconnect(pid)` 关闭对应事项：仍有其他 pending → 输出更新后的 `paused`；全部清空 → 自动输出 `resumed { frame }`；`decide(...)` 委托投票并按结果输出 `pause` 更新或 `resumed`；`tick(...)` 推进等待/投票/冷却计时输出投票事件与更新后的 `paused`/`resumed`；`game_paused()` 在任一项 pending 或中继暂停期间为真；
  - 中继同意暂停：`relay_consent_begin(request_id, now)` 冻结全部计时（期间 `tick` 不推进 `VoteBoard`、不产生事件），`relay_consent_end(now)` 解除并累计冻结时长（封顶 30 秒，`RELAY_CONSENT_PAUSE_MAX_MS`）；`tick` 在到达 30 秒上限时自动解除并通过 `PauseTick.relay_consent_expired` 返回 `request_id` 供调用方广播超时；等待截止、20 秒投票窗口、30 秒冷却均按剩余时间顺延，暂停期间新登记的掉线等待从解除后完整起算；
  - `ProtocolMessage` 新增 `paused` / `resumed` 消息（`PauseReason::{Disconnect, MultiDisconnect}`、`PausedPending`、`Paused`、`Resumed`）；边界：不实现 `relay_consent_pause/resume` 发送层与中继选举、不执行 `player_forfeit`/对局结算、不写录像、不做传输；测试覆盖掉线与重连暂停/恢复、多事项与投票中掉线剔票重算、判负移除与继续等待冷却更新、中继暂停冻结等待/投票/冷却并 30 秒超时解除、冻结封顶 30 秒与暂停期间掉线等待保留（共 5 个），另有 `messages` 1 个 `paused`/`resumed` JSON 形状与往返测试。
- `relay_consent`：中继候选同意与 30 秒超时状态机（`RelayConsentManager`，纯离线）：
  - 候选过滤：仅在线、公网可达、非房主、桌面端玩家；已进入本房间 `relay_rejected[]` 或当前已选中继者跳过，按 pid 升序确定性选择；`relay_auto_accept=true` 候选无需弹窗直接输出 `relay_elected(auto=true)`；无任何候选返回 `Exhausted`；
  - 弹窗请求：默认候选生成 `relay_consent_pause(room_id, request_id, candidate_pid, expires_ms=now+30000, reason="relay_consent")`（仅对局中先广播）与单播 `relay_consent_req { room_id, host_pubkey, expires_ms, request_id }`；等待大厅阶段只发 req 不发 pause；
  - `on_consent(request_id, candidate_pid, accept, now, candidates)`：同意 → 广播 `relay_consent_resume(result=accepted, next_candidate=false)` 并 `relay_elected(peer_id, addr)`；拒绝 → 加入拒绝名单、广播 `resume(result=rejected, next_candidate)` 并立即推进下一候选（新 30 秒期限与新 request_id；下一候选自动同意则直接 `relay_elected(auto=true)`，否则对局中再次先 pause 再 req）；`tick(now, candidates)` 在 30 秒到期按 `timeout` 结算并推进；迟到/错误/未知请求返回 `LateResponse`/`CandidateMismatch`/`NoActiveRequest` 且不改状态；
  - `ProtocolMessage` 新增 `relay_consent_req` / `relay_consent` / `relay_consent_pause` / `relay_consent_resume` / `relay_elected`；边界：不生成 `relay_changed`、不执行路径切换/启动内嵌 relay、不写录像、不做发送与计时器，与 `PauseCoordinator` 的 `relay_consent_begin/end` 接线由会话层完成；测试覆盖候选过滤与自动同意、对局中 pause+req 及同意、拒绝推进与超时推进、自动同意下一候选、等待大厅无 pause 与 30 秒超时、重新评估跳过已选中继（共 6 个），另有 `messages` 1 个五类消息 JSON 形状/往返测试。
- `spectator_exit`：观众离席与房主提前释放观战席位协调器（`SpectatorExitCoordinator`，纯离线）：
  - `spectator_disconnected(sid, device_id, name, token_expires_at_ms, wait_ms, now, phase)`：等待大厅掉线立即启动 `now+wait_ms` 倒计时；对局中掉线保留席位至本局结束（不启动倒计时）。重复登记忽略；`spectator_reconnected(sid, device_id)` 仅同设备取消等待；
  - `release_spectator(requester_pid, target_sid, now, phase)`：仅房主（`NotHost`）、仅等待大厅（`NotInLobby`）、仅处于掉线等待倒计时的观众（`NotPendingSpectator`）；成功后清除房内待重连状态并输出 `spectator_left(reason="host_released_disconnected")`，并在原令牌未过期时调用 `SpectatorQueue::release` 保留原 `sid`/令牌至原 `expires_at` 供同设备重连恢复；过期令牌仍广播 left 但不入队；
  - `tick_lobby_timeout(now, phase=Lobby)` 到期按 sid 升序输出 `spectator_left(reason="lobby_timeout")`，不登记恢复队列（之后按新观众重入、不补发历史）；`on_return_lobby(allow_midgame_spectate, now)`：关闭中途观战时对局中掉线未重连者立即输出 `spectator_left(reason="round_end_unreconnected")`（不入队），开启中途观战时从回大厅时刻起启动等待大厅倒计时；
  - `ProtocolMessage` 新增 `spectator_left`（`SpectatorLeft { sid, reason }`，原因含 `host_released_disconnected`/`lobby_timeout`/`round_end_unreconnected`）；边界：不改 `Lobby`/`RejoinBook`/成员列表/黑名单/票据/观战席计数，不发送消息、不写录像、不处理踢出（`kick` 对 pending 观众返回 `use_release_spectator` 由踢人层后续接线）、`on_slot_freed`/恢复广播仍由 `SpectatorQueue` 调用方处理；测试覆盖房主校验/原席恢复/换设备、过期令牌不入队、等待大厅超时与重连取消、对局中关闭中途观战回大厅释放、对局中开启中途观战回大厅启动倒计时（共 5 个），另有 `messages` 1 个 `spectator_left` 三种原因 JSON 形状/往返测试。
- `kick`：踢人/拉黑与解除拉黑协调器（`KickCoordinator`，纯离线）：
  - `kick_confirmation(requester_pid, target)` 与 `execute_kick(requester_pid, target, now_ms)` 共用校验：仅房主（`not_host`）、不能踢房主自己（`cannot_kick_host`）、目标不存在（`target_not_found`）；等待大厅可踢玩家/观众，但掉线等待重连中的玩家拒绝 `target_pending_reconnect`、掉线倒计时中的观众拒绝 `use_release_spectator`（改用 `release_spectator` 不拉黑）；对局中只能踢观众（玩家 `player_not_kickable_in_game`，离线保留席位玩家同样拒绝），对局中掉线保留席位的观众可踢并立即释放（R134）；
  - 被踢玩家一律保留原 pid/昵称/原席位（`PlayerPresence::Reserved`，占名额；非系列赛同样保留，v5.7 Q8 B），观众立即移出观战席；目标设备 `device_id` 进入拉黑名单（`BanEntry { device_id, role, pid, sid, name, banned_at_ms, series_generation }`，仅 `unban` 或房间销毁解除），`is_banned/ban/banned_devices` 供准入层拒 `kicked`；
  - 踢人确认 `KickConfirmation.other_identities` 列出同设备在本房全部其他身份（在线、掉线等待、保留席位、`withdrawn`、观众在线/掉线等待；无活跃会话的保留身份同样列出，R166/R172）；`KickOutcome { banned, seat_preserved, same_device_roles, linked, pending_removals }` 可生成 `kicked(host_kick)`、`member_kicked(device_fp, same_device_roles[])` 与逐会话 `session_evicted(same_device_kick, immediate_forfeit)`；
  - 同设备另一会话联动：对局中玩家立即按 `voluntary_forfeit` 判负离房并保留席位/积分（`PlayerMatchForfeit`）；等待大厅玩家按大厅主动退出（非系列赛 `seat_released=true` 释放席位、系列赛锁定期间保留席位/积分，`PlayerLobbyExit`）；观众立即释放观战席（`SpectatorReleased`）；原本处于掉线等待/投票/冷却的会话取消等待并记入 `pending_removals`（供 `PauseCoordinator`/`VoteBoard` 接线移除 `paused.pending[]`、当前轮投票与冷却）；仅离线保留/`withdrawn` 身份时不联动只拉黑；
  - `unban(requester_pid, device_id)`：仅房主（`not_host`）、未在拉黑名单返回 `not_banned`；只移除拉黑不豁免口令/票据。观众：等待大厅或对局中允许中途观战且观战席有空位可立即再观战（`can_rejoin_now=true`），席满 `spectator_full`、对局中关闭中途观战 `midgame_spectate_disabled`；玩家：等待大厅（含系列赛锁定期间可回原席）`can_rejoin_now=true` 且 `seat_reserved/preserved_pid` 标出保留席位与原 pid，对局中解除 `round_in_progress`（须等本局结束回等待大厅）；`series_generation` 与拉黑时不同 → `new_series_since_ban=true`（保留原席位但新系列赛积分从 0 计）；`to_member_unbanned(preserved_series_score)` 生成 `member_unbanned`；
  - `device_fingerprint(device_id)` = `SHA-256("snake-device-fp/1" ‖ device_id)` 前 16 位小写 hex（`member_kicked.device_fp`，不暴露 `device_id` 原文）；`ProtocolMessage` 新增 `kicked` / `member_kicked` / `session_evicted` / `member_unbanned`；
  - 边界：不持有积分/票据/`rejoin_token`/暂停与投票状态机本身，`player_forfeit`/`leave_lobby`/`spectator_left` 广播由对应层按 `LinkedEffect` 生成，`MemberUnbanned.preserved_series_score` 由系列赛账本提供；未改 `Lobby`/`RoomSession`/`RejoinBook`，未接发送层与录像；测试覆盖房主权限与等待/掉线守卫、等待大厅踢玩家拉黑保留席位、踢观众联动在线玩家（非系列赛释放/系列赛保留）、掉线等待会话取消（大厅与对局中）、对局中只能踢观众与联动判负/掉线观众、确认清单列出全部离线身份与无设备目标、`unban` 各类准入判定与跨系列赛（共 7 个），另有 `messages` 1 个四类消息 JSON 形状与往返测试。
- `forfeit`：对局中玩家判负离房（`player_forfeit`）协调器（`ForfeitCoordinator`，纯离线）：
  - `begin_match(pids)` 登记本局在房玩家名册并清空上一局判负记录，`return_to_lobby()` 回到等待大厅并清空名册/判负记录；`roster()`/`forfeited_by()`/`remaining_players()`/`is_active()`/`is_forfeited()` 供结算与界面读取；
  - `forfeit(pid, ForfeitReason, frame, series_score_before)`：非房主玩家对局中主动退出（含已死亡玩家，v6.4 Q24 A）传 `VoluntaryForfeit`，掉线超时投票判负（`vote_result.forfeit=true`）传 `DisconnectForfeit`；两者均广播 `reserved_seat=true`（保留原 pid/昵称/原席位与系列赛积分 `series_score_before`，不拉黑、席位占玩家名额）。**主动退出（`voluntary_forfeit`）**：其余玩家继续对局至正常结束；**掉线投票判负（`disconnect_forfeit`）**：立即结束本局（`continued=false`，不附 `last_player_remaining`，v5.0 Q3 A，由 `settle` 生成 `end(reason="disconnect_forfeit")`）。`forfeit_via_same_device_kick(pid, frame, series_score_before)` 用于 `kick::LinkedEffect::PlayerMatchForfeit` 联动，固定 `reason=voluntary_forfeit` 且 `via_same_device_kick=true`（v5.9 Q4 B，其余玩家继续对局）；
  - `remaining_players` = 名册减去已判负集合（升序）；`VoluntaryForfeit` 下 `continued = remaining.len() > 1`，`remaining.len()==1` 时 `continued=false` 并附 `last_player_remaining=true`（立即停止 tick 进入 `last_player_remaining` 结算，最终胜负/分数由 `settle` 的统一 `decide` 计算），`remaining.len()==0` 时 `continued=false` 且不附 `last_player_remaining`；`ForfeitOutcome { message, continued, last_player_remaining, match_ended, forfeited_by }` 中 `forfeited_by` 为累计升序列表（即 `end.forfeited_by[]`）；
  - 错误码：不在对局/等待大厅退出/观众离席 `not_in_match`、非本局名册 `unknown_player`、已判负重复请求 `already_forfeited`、房主对局中走 `host_disband_required`（应走“退出并解散房间”的 `host_disbanded` + `room_closing`，不走 `player_forfeit`）；
  - `ProtocolMessage` 新增 `player_forfeit`（`PlayerForfeit { pid, reason, continued, frame, series_score_before?, remaining_players, reserved_seat, via_same_device_kick?, last_player_remaining? }`，可选字段缺省不序列化）；
  - 边界：不计算胜负/分数/系列赛积分（`series_score_before` 由 `SeriesLedger` 提供），不改 `Lobby`/`RejoinBook`/`RoomSession` 席位与重连票据，不生成 `end` 结算（由 `settle` 负责）、不写录像、不发送消息、不追踪玩家存活（已死亡者主动退出同规则）；
  - 测试覆盖主动退出继续对局、大厅/房主/未知/重复拒绝、剩 1 人 `last_player_remaining`、掉线投票判负累计与结算、同设备踢出联动标记、回大厅与下一局重置（共 6 个），另有 `messages` 1 个 `player_forfeit` 三种情形 JSON 形状/往返测试。
- `round_flow`：开局 `start` / 回等待大厅 `return_lobby` / 新系列赛 `new_series` 消息组装（纯离线）：
  - `ProtocolMessage` 新增 `start`（`StartMessage { match_id, round_no, frame=0, frame_seed, series_id?, series_mode, series_round_no, series_score[], series_locked, room_kind, spawn_assignments[] }`，复用 `snake_core::SpawnAssignment`）、`return_lobby`（`ReturnLobbyMessage { after_match_id, room_phase, players[], spectators[], standings[], series_id?, series_mode, series_round_no, series_score[], series_complete, series_status, series_locked, series_winner?, withdrawn[], allow_spectator_to_player, can_start_new_series, can_start_standalone }`）与 `new_series`（`NewSeriesMessage { series_id, series_mode, series_target_n?, series_rounds?, series_round_no=0, series_score[], series_status, series_locked }`）；
  - `build_start(&Lobby, &WelcomeContext)`：要求 `lobby.phase == Playing` 且 `WelcomeContext` 已注入 `match_id`（非空）与 `seed`；`room_kind` 按本局真人数量动态固化（≥2 真人 `multiplayer`，否则 `human_vs_ai`）；`spawn_assignments[]` 由 `snake_core::assign_spawns` 按 §9.4.3（`join_seq+pid` 基础顺序 + `spawn_seed` 洗牌）为全部 `SeatStatus::Active` 在座玩家生成（保留/已退出席位不参赛）；`round_no = lobby.round_no`、`frame = 0`；
  - `start` 系列赛字段：仅进行中的 `first_to_n`/`fixed_rounds` 系列赛（有 `series_id` 且 `series_status=active`）携带 `series_locked=true`、`series_round_no = 已打局数 + 1` 与累计积分；`casual`（`series_id=null`、`series_round_no=0`、`series_score=[]`、`series_locked=false`）；`standalone` 或系列赛已结束/中止后的“开始下一局”一律降级为 `series_id=null, series_mode=standalone, series_round_no=0, series_score=[], series_locked=false`（v4.9 Q4 C）；
  - `build_return_lobby(&Lobby, after_match_id, &SeriesSnapshot, series_winner)`：要求 `lobby.phase == Lobby`（已调用 `Lobby::return_to_lobby`）；成员/观战列表来自大厅槽位、`withdrawn[]` 为 `SeatStatus::Withdrawn` 玩家 pid（升序）、`series_complete = series_status==completed`；`series_locked` 口径同 `is_series_locked`；`allow_spectator_to_player = !series_locked && 玩家席位有空位`；`can_start_new_series = !series_locked`；`can_start_standalone = true`；非系列赛（`casual`/`standalone`）回大厅时 `series_id=null`、`series_score=[]`、`series_round_no=0`；
  - `build_new_series(&Lobby, series_id, mode, target_n?, rounds?)`：仅等待大厅、仅 `first_to_n`（1~7 胜，默认 3）或 `fixed_rounds`（2~9 局，默认 3），按 `series::SeriesConfig::validate` 校验，模式与不相关参数冲突（如 `first_to_n` 带 `rounds`）拒绝；输出 `series_round_no=0`、`series_score=[]`、`series_status=active`、`series_locked=true`；
  - 错误码：`not_in_lobby`、`not_in_match`、`missing_match_context`、`not_enough_players`、`invalid_series_config`；附 `is_series_locked`、`spawn_summary`、`default_board` 辅助；
  - 边界：不推进 tick、不写录像、不改 `Lobby` 状态、不生成 `match_id`/`frame_seed`、不计算系列赛积分、不发送消息；未包含方案仅在消息表出现一次的 `return_lobby.series_champion` 展示字段（冠军由 `series_winner` 与 `standings`/`series_score` 推导）；
  - 测试覆盖进行中系列赛 `start` 字段与出生槽位可复算、`casual`/已结束/已中止降级与 `human_vs_ai`、阶段与上下文缺失/空串拒绝、进行中系列赛回大厅锁定与禁用转职、系列赛结束后解锁/满座/非系列赛回大厅、`new_series` 合法与越界/冲突参数、`is_series_locked` 组合（共 7 个），另有 `messages` 1 个 `start`/`return_lobby`/`new_series` JSON 形状与往返测试。
- `seat_release`：强制释放保留席位 `seat_released` 与二次确认/倒计时/系列赛联动（纯离线）：
  - `ProtocolMessage` 新增 `seat_released`（`SeatReleased { target_pid, reason="host_force_release", remaining_players, seats_free }`，`SeatReleaseReason::HostForceRelease`）；不携带 `forfeited_by[]`、不拉黑设备；
  - `seat_release_confirmation(&Lobby, Option<&SeriesLedger>, requester_pid, target_pid)`：只读生成二次确认框内容（`target_pid/target_name/target_seat`、`rejoin_token_invalidated=true`、`device_banned=false`、`spectator_session_unaffected=true`、`series_score_preserved{wins,points}?`、`series_locked`、`can_rejoin_as_new_player=!series_locked`、`can_rejoin_as_new_spectator=true`、`invisible_spectator_allowed=series_locked`、`same_device_spectators[{sid,name,online}]`、`requires_same_device_ack`）；
  - `release_reserved_seat(&mut Lobby, requester_pid, target_pid, ack_same_device_spectator, now_ms, Option<&mut RejoinBook>, Option<&mut SeriesLedger>)`：委托 `Lobby::force_release_seat`（仅房主 `not_host`、仅等待大厅 `not_in_lobby`、目标不可释放 `seat_not_releasable`，细分 `block()` 为 `target_online`（重连先成功，R215 串行裁决）/`would_leave_only_host`（R176）/`seat_not_releasable`；同设备有观众但未勾选“我已知晓”返回 `same_device_ack_required` 且状态不变）；
  - 成功后输出 `SeatReleaseOutcome { message, countdown_cancelled, countdown_rearmed_start_at_ms, start_gate, rejoin_token_revoked, series_choice_prompt, audit_event, events }`：撤销原玩家 `rejoin_token`（`rejoin_token_revoked=Some(bool)`，未注入账本为 `None`）；系列赛账本标 `withdrawn=true` 并保留已有胜场/积分，强释后只剩 1 名有冠军资格真人时 `series_choice_prompt=Some(pid)` 供调用方立即发 `series_last_choice_req`（R191，唯一有资格者为 AI 时账本自行结算不返回）；3 秒倒计时期间强释报 `auto_start_cancelled(reason="seat_released")` 并按新名单决定是否重新倒计时（`countdown_cancelled`/`countdown_rearmed_start_at_ms`）；`start_gate` 给出 `Ready` 或 `Unmet { need_more_players, unready_pids }`（R158/R159，开始按钮置灰口径）；审计事件 `seat_force_released { pid, round_no=null }`（不进 `forfeited_by[]`）；
  - 边界：不发送/加密消息、不改观战席与黑名单、不管理隐身观战会话（仅给 `invisible_spectator_allowed` 口径）、不写 `SeriesLedger` 的 `force_released` 展示标记（`SeriesStanding` 尚无该字段，留待摘要落盘轮）；
  - 测试覆盖确认框列出同设备观众与保留积分、非房主/对局中拒绝、同设备观众需勾选后成功且观众会话保留、在线/仅剩房主/房主或未知目标拒绝且状态不变、倒计时取消并按新名单重排与门禁、撤销令牌与系列赛 withdrawn/唯一有资格者提示（共 6 个），另有 `messages` 1 个 `seat_released` JSON 形状与往返测试。
- `match_state`：对局每 tick 全量状态 `state` 与方向意图 `input` 校验（纯离线）：
  - `ProtocolMessage` 新增 `state`（`StateMessage { frame, status("running"/"ended"), snakes[{pid, alive, head[2], body[[x,y]], dir, score}], foods[[x,y]], corpse_foods?、obstacles?（方案示例之外的无损扩展，为空时不序列化）, applied_inputs[{pid, dir}] }`，`StateStatus::{Running, Ended}`、`StateSnake`、`StateInput`；`head = body[0]`，坐标统一 `[x, y]`）与 `input`（`InputMessage { pid, seq, dir }`，观众不发送）；
  - `state_for_game(&Game)` / `state_from_snapshot(&FrameSnapshot, applied)`：由 `snake_core::Game` 当前帧快照与 `frame == frame` 的最近一条 `applied_inputs` 记录组装，`ended` → `status="ended"`；
  - `InputGate`（`new`/`begin_match(&[(pid, dir)])`/`end_match`/`sync_snapshot(&FrameSnapshot)`/`on_input(Role, &InputMessage)`/`violations(pid)`）：观众发 `input` → `Disconnect(spectator_input)`；未开局/已结束 → `Dropped(not_running)`；名册外 pid → `Disconnect(unknown_player)`；已死亡玩家 → `PlayerDead`（错误码 `player_dead`，不打断连接、不计违规次数、不消耗 `seq`）；`seq <= last_seq` 丢弃并累计违规，满 `INPUT_SEQ_VIOLATION_LIMIT=5` 次 → `Disconnect(seq_violation_limit)`；同帧已接受过该玩家输入 → `Dropped(same_frame_duplicate)`（只取第一条）；与当前方向（以服务端快照/`begin_match` 初始方向为准）180° 相反 → `Dropped(opposite_direction)`；其余 `Accepted { pid, dir }` 交调用方 `Game::queue_input`；`sync_snapshot` 帧号前进时解除同帧标记，`begin_match` 重置 `seq`/违规计数/帧号；
  - 单条 `input` 大小上限 `INPUT_MAX_MESSAGE_BYTES=4096` 及判定 `input_within_size_limit(bytes)`（超限由传输层断开）；
  - 边界：不发送/加密消息、不推进 tick、不做传输层分帧与断开动作（只返回处置结论）、不处理 AI 输入与 `decide`；
  - 测试覆盖与方案示例字段形状（3 人局 step 后 `state` JSON 逐字段、无扩展字段时为示例形状）、结束状态与扩展字段/空身体回退/`applied_inputs` 往返、同帧只取第一条与快照方向决定反向丢弃、`seq` 回退计数满 5 断开与 4 KB 边界、死亡玩家 `player_dead` 不断开且不计违规、观众/未知 pid 断开与未开局/结束丢弃及 `begin_match` 重置（共 6 个），另有 `messages` 1 个 `input`/`state` JSON 形状与往返测试。
- `series_choice`：系列赛唯一有冠军资格玩家选择流程 `series_last_choice_req` / `series_last_choice` / `series_last_choice_result` / `series_finished`（纯离线）：
  - `ProtocolMessage` 新增 `series_last_choice_req`（`SeriesLastChoiceReq { series_id, target_pid, options=["finish_now","continue"], deadline_ms }`，`deadline_ms = now_ms + 30000`）、`series_last_choice`（`SeriesLastChoiceMessage { series_id, choice }`，C→H 仅该玩家）、`series_last_choice_result`（`SeriesLastChoiceResult { series_id, target_pid, choice }`，`continue` 后广播；方案未定义字段，取最小必要集）、`series_finished`（`SeriesFinished { series_id, series_status, series_complete, series_winner }`，`series_status` 沿用 `SeriesStatus::Completed` 表示方案文字中的 `"normal"`）；
  - `SeriesChoiceGate`（`new`/`request(&Lobby, &SeriesLedger, now_ms)`/`tick(&Lobby, &mut SeriesLedger, now_ms)`/`on_last_choice(&Lobby, &mut SeriesLedger, sender_pid, &SeriesLastChoiceMessage, now_ms)`/`pending`/`paused_for_host`/`clear`）：`request` 仅等待大厅且账本 `last_choice_prompt()` 为 `Some(pid)` 时发出 30 秒请求（同一弹窗进行中重复调用不重置截止时间；唯一有资格者为 AI 时账本已自行结算不弹窗，可用 `series_finished_message(&SeriesLedger)` 生成夺冠广播）；`finish_now` → 账本记 `termination_reason=finish_now`/`series_winner=pid`，广播 `series_finished`（`series_locked_after=false`）；`continue` → 系列赛保持 active、`series_locked=true`，广播 `series_last_choice_result`，之后单局结算/回到等待大厅再次 `request` 会重新弹窗（Q5 A）；
  - 超时：`tick` 到期（或 `on_last_choice` 遇到超时后到达的消息）自动按 `finish_now` 处理并广播 `series_finished`，写事件 `series_last_choice_timeout { auto:"finish_now", target_is_host }`，超时后到达返回 `vote_closed` 且只结算一次；唯一有资格者为非房主且掉线时仍 30 秒自动夺冠（v5.4 Q1 A）；唯一例外：唯一有资格者正是掉线房主时不弹窗、不启动也不执行 30 秒自动夺冠（`paused_for_host=true`，取消弹窗），等房主重连后再次 `request` 重新计时（房主掉线超时优先，v5.3 Q7 B）；
  - 错误码：非唯一有冠军资格玩家 `forbidden`、请求未开放/已关闭/已超时或 `series_id` 不匹配 `vote_closed`、非等待大厅 `not_in_lobby`；事件 `series_last_choice_request`/`series_last_choice`/`series_last_choice_result`/`series_last_choice_timeout`/`series_finished` 可 JSON 往返；`request_event` 把请求转成事件；
  - 边界：不发送/加密消息、不管理房间计时器、不改 `Lobby` 的 `series_locked`/`series_active`/席位（只给 `series_locked_after` 建议值）、不推进单局结算、不写系列赛摘要独立字段（摘要仅体现为 `termination_reason=finish_now` 与 `series_winner`）；
  - 测试覆盖请求条件（未打局/非唯一/离开大厅不弹、AI 唯一不弹且可生成 `series_finished`、同弹窗不重置截止时间）、`continue` 广播与再次弹窗及非有资格者 `forbidden`/重复答复 `vote_closed`、`finish_now` 广播 `series_finished` 与解锁、非房主掉线仍超时自动夺冠、掉线房主暂停/重连重新计时/掉线再取消/在线到期夺冠、超时后迟到消息只结算一次并回 `vote_closed` 及对局中 `not_in_lobby`（共 6 个），另有 `messages` 1 个四类消息 JSON 形状与往返测试。
- `lobby_ops`：等待大厅成员指令（`ready`/`ai_add`/`ai_remove`/`ai_change_difficulty`）与名册广播（`members_updated`/`member_switched`）离线接线（纯离线）：
  - `ProtocolMessage` 新增 `ready`（`ReadyMessage { pid, ready }`，C→H）、`members_updated`（`MembersUpdated { players: Vec<WelcomePlayer>, spectators: Vec<WelcomeSpectator>, round_no, series_locked }`，H→广播；方案未定义字段，取最小必要集并复用 `welcome` 名册槽位）、`member_switched`（`MemberSwitched { sid, new_pid, name, at_round_no }`，H→广播）、`ai_add`（`AiAdd { count, difficulties: Vec<AiDifficulty> }`，`count` 与 `difficulties.len()` 即 AI 个数且 1~3）、`ai_remove`（`AiRemove { pid }`）、`ai_change_difficulty`（`AiChangeDifficulty { pid, new_difficulty }`）；
  - `Lobby` 新增 `add_ai_batch(actor_pid, &[AiDifficulty], now_ms)`（抽出 `insert_ai` 供单只/批量共用）：先整体校验房主/等待大厅/允许 AI 补位/新增后 AI 总数 ≤3/新增后座位数 ≤ `max_players`，任一不满足不改状态；通过后逐个分配（或恢复 withdrawn）pid，只产生一次 `MembersUpdated` 与一次倒计时取消/重排（`AiRosterChanged`）；
  - `lobby_ops` 模块提供 `handle_ready`（委托 `Lobby::set_ready`；房主 `host_cannot_ready`、非等待大厅 `not_in_lobby`、掉线 `player_not_online`）、`handle_ai_add`（错误优先级：`not_host` → `not_in_lobby` → `ai_disabled_by_host` → `count` 为 0 或与 `difficulties.len()` 不符 `invalid_config{detail:"ai_add_count_invalid"}` → 超 3 个 `ai_limit_reached` → 座位不足 `room_full`；成功返回 `AiAddOutcome { added_pids, events }`）、`handle_ai_remove`、`handle_ai_change_difficulty`（旧 AI 标 withdrawn 保留积分、新 AI 新 pid 按新难度取最小可用序号）；
  - 广播组装：`members_updated_message(&Lobby)` 生成当前名册快照；`member_switched_message(&Lobby, &LobbyEvent)`（`at_round_no = lobby.round_no + 1`）；`roster_broadcasts(&Lobby, &[LobbyEvent])` 只输出名册/转职消息（首个名册变化事件处输出一条 `members_updated` 最终快照）；`lobby_broadcasts(&Lobby, &[LobbyEvent])` 按事件顺序合并 `auto_start_*` 倒计时消息、`member_switched` 与 `members_updated`（保持“成员变化在前、倒计时取消/重排在后”的既有口径）；`is_roster_event` 判定名册类事件；
  - 边界：不发送/加密消息、不做 PSK/票据/PoP 校验（`switch_role` 由 `session`/上层负责）、不处理 `invite_*`/`join_rejected`/`error`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`/`decide`；
  - 测试覆盖 `ready` 名册刷新与 `members_updated`/倒计时广播顺序及房主/掉线错误、`ai_add` 批量原子校验（非房主/`count` 不一致/超 3 个/关闭补位/座位不足/对局中）与事件广播、系列赛进行中批量添加恢复 withdrawn AI 并按难度独立编号、`ai_remove`/`ai_change_difficulty` 新 pid/withdrawn 记录/错误码/倒计时重排/对局中拒绝、观众转玩家 `member_switched`（`at_round_no=round_no+1`）后名册快照、空事件/无关事件不广播与多事件只输出一条快照（共 6 个），另有 `messages` 1 个六类消息 JSON 形状与往返测试。
- `invite_flow`：邀请请求/签发流程 `invite_request` → `invite_issued` / `error` 离线接线（纯离线）：
  - `ProtocolMessage` 新增 `invite_request`（`InviteRequest { kind: Role }`，C→H，`player`/`spectator`）、`invite_issued`（`InviteIssued { code_kind, code6, psk, role, visibility, short_ticket, ticket_uses, oneclick_url, pw_enc?, expires_at }`，H→请求者；`InviteCodeKind::{RoomCode("room_code"), SpectatorCode("spectator_code")}`、`InviteTicketUses::{One(1), Reusable("reusable")}` 手写序列化）、`error`（`ErrorMessage { code, msg, retry_after_ms? }`，H→C）；
  - `invite_flow` 模块提供 `check_invite_request(&RoomAdmissionConfig, &Lobby, &InviteRequester, Role)`（只读校验，判定顺序：非成员 `not_permitted` → 隐藏房非房主 `hidden_root_only` → 非房主且 `allow_member_invite=false` `invite_disabled_by_host` → 对局中：`player` 一律 `game_in_progress`，`spectator` 非房主 `host_only_in_game`、房主但 `allow_midgame_spectate=false` `spectate_disabled` → 席位上限：玩家满 `room_full`、观战满 `spectator_full`）、`handle_invite_request`/`handle_invite_request_for`（校验通过后委托 `RoomSession::issue_invite` 做 5 秒频控与签名票据，成功组装 `invite_issued`）、`invite_issued_from`/`invite_issued_message`；
  - 签发内容：玩家 `code_kind=room_code` + 6 位房间号 + `ticket_uses=1`；观战 `code_kind=spectator_code` + 独立 6 位观战码 + `ticket_uses="reusable"`；均返回 `short_ticket`、`oneclick_url`、`expires_at = now_ms + invite_ticket_ttl_sec × 1000`（默认 600 秒）；`pw_enc` 本层恒不生成（`None`）；
  - 频控口径：`RoomAdmission::issue_invite` 按 `member_key` 每 5 秒最多 1 次（玩家/观战合并计数；房主 `is_host=true` 豁免频控，不检查也不写入窗口；权限/阶段/席位失败不占额度），超限 `invite_rate_limited { retry_after_ms }`；
  - 错误：`InviteRequestError::{NotPermitted, HiddenRootOnly, InviteDisabledByHost, GameInProgress, HostOnlyInGame, SpectateDisabled, SpectatorFull, RoomFull, InviteRateLimited{retry_after_ms}, Admission(AdmissionError)}`（`code()`/`retry_after_ms()`/`message_text()`/`to_error_message()`/`to_protocol_message()`；准入层其他错误统一回退 `invite_rejected`）；
  - 边界：不发送/加密消息、不做口令密文与二维码渲染、不校验 PSK/票据（加入与转职消耗由 `session` 负责）；
  - 测试覆盖房主/成员签发玩家与观战邀请（码型、票据次数、一键链接、TTL、`pw_enc=None`、非房主成员 5 秒窗口内限流与窗口后恢复、房主连续签发不受频控、成员经 `requester_for` 独立额度、JSON 往返）、隐藏房与关闭成员邀请错误及房主豁免、对局中规则（`game_in_progress`/`host_only_in_game`/`spectate_disabled`/`spectator_full` 与腾出席位后成功，失败不占频控）、大厅席位上限与频控（玩家/观战合并计数、`retry_after_ms`、按 `member_key` 独立（房主豁免）、错误 JSON 形状）、全部错误码/文案/`retry_after_ms`/`ProtocolMessage::Error` 往返与回退分支（共 5 个），另有 `messages` 1 个三类消息 JSON 形状与往返测试。
- `decide_flow`：掉线裁决 `decide` 上行接线与暂停/投票事件→线协议消息映射（纯离线）：
  - `ProtocolMessage` 新增 `decide`（`DecideMessage { choice: VoteChoice(forfeit/keep_waiting), target_pid, vote_round }`，真人玩家→H，含已死亡真人；AI 不发、房主掉线不适用；投票人身份由连接层已认证的玩家席位确定，不写入消息体）；
  - `decide_flow` 模块提供 `vote_event_to_message`/`pause_event_to_message`/`pause_events_to_messages`（`PauseEvent::{Vote(VoteStart|VoteEligibleUpdate|VoteResult), Paused, Resumed}` → `vote_start`/`vote_eligible_update`/`vote_result`/`paused`/`resumed`，保持原顺序）、`vote_error_message`（`VoteError::NotPending|VoteClosed` → `vote_closed`、`AlreadyVoted` → `already_voted`、`VoteCooldown` → `vote_cooldown`、`NotEligible` → `forbidden`）、`handle_decide(&mut PauseCoordinator, voter_pid: Option<u8>, &DecideMessage, now_wall, frame) -> Result<Vec<ProtocolMessage>, ErrorMessage>`（观众/未知连接 `None` → `forbidden`，否则委托 `PauseCoordinator::decide`；非关闭票/未触发广播返回空，判负关闭最后事项末尾带 `resumed`，仍有其他 pending 末尾带更新后的 `paused`）；
  - `PauseCoordinator` 口径修正：`decide` 判负移除目标、`on_reconnect` 重连关闭自身事项后，更新广播的 `paused.who` 取剩余 pending 的首个目标（原先会指向刚关闭/已恢复的 pid），`deadline_ms` 随之对齐；
  - 边界：不发送/加密消息、不执行 `player_forfeit`/`end` 结算、不维护 `paused.pending[]` 之外的对局状态、不推进计时（仍由调用方 `tick` 驱动）；
  - 测试覆盖五类事件→消息顺序/JSON 形状/往返、`forfeit` 严格过半判负并 `resumed`、`keep_waiting` 全员投完进冷却/冷却期满自动第 2 轮/再判负恢复、全部错误码（`forbidden`/`vote_closed`/`already_voted`/`vote_cooldown` 与冷却未 tick 不开轮、窗口到期）、已死亡真人与死亡房主仍可投且 AI 不进 `eligible`、多 pending 逐个裁决时 `vote_result`+`paused` 更新（`who` 指向剩余目标）与最后清空 `resumed`（共 6 个），另有 `messages` 1 个 `decide` JSON 形状与往返测试。
- `switch_flow`：观众转玩家 `switch_role` 上行接线（`switch_role` → `member_switched`/`members_updated`/`welcome` 或 `switch_rejected`，纯离线）：
  - `ProtocolMessage` 新增 `switch_role`（`SwitchRoleMessage { proto, role, psk_proof, invite_ticket?, client_ver }`，C→H，仅观众本人已认证连接；`role` 固定 `"player"`，无票据时 `invite_ticket` 省略不序列化）、`switch_rejected`（`SwitchRejected { reason: SwitchRejectReason }`，H→本人）；
  - `SwitchRejectReason` 扩展为 9 个取值并统一 `code()`/`message_text()`：新增 `BadPsk("bad_psk")`（连接层口令复核失败）与 `HostUnavailable("host_unavailable")`（R201 倒计时期间房主掉线冻结）；`RoomSession::switch_spectator_to_player` 在阶段检查后补 `host_frozen()` → `host_unavailable`，`map_lobby_switch_error` 同步映射（此前被兜底成 `role_not_spectator`）；
  - `switch_flow` 模块提供 `precheck_switch_role(&Lobby, &AuthenticatedIdentity, &SwitchRoleMessage)`（只读：`role` 字段非 `player` → `error{code:"not_supported"}` → 连接非观众或本房无该设备观战席 `role_not_spectator` → 同设备持任一玩家席位/身份 `role_already_active`）、`handle_switch_role(&mut RoomSession, &AuthenticatedIdentity, &SwitchRoleMessage, psk_ok: bool, now_ms, &WelcomeContext) -> Result<SwitchOutcome, SwitchRoleError>`、`switch_rejected_message(reason)`、`SwitchRoleError::{UnsupportedRole, Rejected(SwitchRejectReason)}`（`code()`/`message_text()`/`to_protocol_message()`）；
  - 校验顺序：`role` 字段 → 观众身份/观战席 → 同设备玩家身份（`role_already_active`，不退出观战席、不消耗票据）→ `psk_ok`（`bad_psk`，同样不动席位与票据）→ 阶段 `not_in_lobby` → 房主冻结 `host_unavailable` → `series_locked` → `room_full` → 隐藏房票据（`invite_required`/`invite_used`，成功后消耗；普通房凭口令即可）；
  - 成功：`SwitchOutcome { broadcasts, welcome }`；`broadcasts` 复用 `lobby_ops::lobby_broadcasts` 按大厅事件输出 `member_switched(sid, new_pid, name, at_round_no=round_no+1)` → 一条 `members_updated` 最终名册快照，若转职发生在 3 秒倒计时期间还带 `auto_start_cancelled(reason="member_switched")` 与重排的 `auto_start_countdown`；`welcome = WelcomeMessage::for_switch_grant`（新 `pid`、玩家身份、新 `rejoin_token`，原观战令牌作废）；
  - 边界：不发送/加密消息、不计算/校验 `psk_proof`（连接层复核后传入 `psk_ok`）、不重新认证连接、不处理 `unban`/`kick`/`bye`/`ping`/`pong`/`lobby_query`/`lobby_announce`；
  - 测试覆盖私人房无票转职（`member_switched`→`members_updated` 顺序、名册与新 `welcome`）、隐藏房无票 `invite_required`/签发一次性玩家票据后成功并消耗/另一观众复用 `invite_used`、口令失败保留观战席与票据可重试、同设备玩家身份优先于口令与票据、对局中/系列赛锁定/席位已满/房主冻结 `host_unavailable`（含会话层直返）、`role` 字段非法 `not_supported`、未入房设备/玩家连接 `role_not_spectator` 与全部原因码/线消息 JSON 往返（共 6 个），另有 `messages` 1 个 `switch_role`/`switch_rejected` JSON 形状与往返测试。
- `heartbeat`：连接保活 `ping`/`pong` 监视与主动退出 `bye` 语义分类（纯离线）：
  - `ProtocolMessage` 新增 `ping`（`Ping { t }`）、`pong`（`Pong { t }`）与 `bye`（`Bye { reason }`，`ByeReason::{LeaveLobby("leave_lobby"), ActiveQuit("active_quit"), Disconnect("disconnect")}`），双向；
  - `HeartbeatMonitor`：发送节拍首次立即到期、此后每 1 秒（`HEARTBEAT_INTERVAL_MS = 1000`）到期；`on_ping` 回显同一 `t` 并刷新存活；`on_pong` 仅接受对得上已发出且未回显的 `ping.t`（不晚于当前时刻）并记录往返时延，重复/未知/未来时间戳忽略且不刷新存活；`note_rx` 供传输层把任意已认证报文记为存活；距最近有效接收满 3 秒（`HEARTBEAT_TIMEOUT_MS = 3000`）`is_timeout` 为真，`timeout_remaining_ms` 供界面倒计时；
  - `classify_bye(role, is_host, phase, reason)`：非房主玩家等待大厅 `leave_lobby` → `LeaveLobby`（不判负）；非房主玩家对局中 `active_quit` → `VoluntaryForfeit`（交 `ForfeitCoordinator`）；房主 `leave_lobby`/`active_quit` → `HostMustCloseRoom`（走“结束房间”/“退出并解散房间”的 `room_closing`/`host_disbanded` 流程）；观众 `leave_lobby` → `SpectatorLeave`（对局中主动退出立即释放观战席位）；`disconnect` 任意角色/阶段 → `PeerDisconnected`（按掉线等待/暂停流程，不走主动判负）；阶段/角色错配返回 `ActiveQuitNotInMatch`、`LeaveLobbyNotInLobby`、`ActiveQuitRequiresPlayer`；
  - 边界：纯离线模块，不发送/加密消息、不维护连接集合，不改 `Lobby`/席位/投票/判负/观众离席状态，不处理 `room_closing`/`kicked`，超时后连接销毁/重连由传输层与会话层负责；
  - 测试覆盖 `ping`/`pong`/`bye` JSON 形状与往返、首次立即发送与每 1 秒节拍、回显与 RTT、3 秒超时边界与任意有效报文续命、重复/未知/未来/迟到 `pong` 处理、`bye` 角色/房主/阶段策略矩阵与错误码（共 7 个）。
- `lobby_discover`：局域网大厅发现 `lobby_query` / `lobby_announce` 与公开房间摘要主机签名（纯离线）：
  - `ProtocolMessage` 新增 `lobby_query`（`LobbyQuery {}`，无字段，广播请求房间摘要，JSON 为 `{"type":"lobby_query"}`）与 `lobby_announce`（`LobbyAnnounce { summary, sig_algo, signer_pubkey, signature }`，公开房主广播）；
  - `LobbySummary` 房间摘要（schema `snake-lobby-summary/1`）：`room_id`、`room_name`、`host_name`、`network_mode`（`auto`/`lan`/`hotspot`/`hotspot_mixed`/`relay_only`）、`visibility`、`allow_hotspot_mixed`、`players`/`max_players`、`spectators`/`max_spectators`、`board_w`/`board_h`、`tick_ms`、`requires_psk`；不含口令、6 位房间号/观战码与私钥；
  - 范围限制：只有公开且非热点混合的普通房间会广播/应答 `lobby_query`；私人/隐藏房返回 `NotPublic` 且 `answer_lobby_query` 返回 `Ok(None)`；热点混合房一律 `HotspotMixedExcluded` 且永不应答（v5.0 Q4 B）；监听端对非公开/热点混合摘要同样拒收；
  - `build_lobby_summary(&Lobby, &RoomAdmission, &LobbySummaryParams)` 从大厅与准入配置组装摘要（房间名经 `validate_room_name` 裁剪校验、房主名取 `Lobby::host()`、人数取 `players.len()`/`spectators.len()`）；`sign_lobby_announce` / `verify_lobby_announce` 用房间套件对应主机密钥（Ed25519 / SM2）对 `snake-lobby-announce-v1` 签名原文签验，`answer_lobby_query` 对应答查询做同样门禁并签发；
  - 广播节拍与监听列表：`LobbyAnnouncer::is_due` 首次立即到期、此后每 2 秒（`LOBBY_ANNOUNCE_INTERVAL_MS = 2000`）到期；`LobbyDirectory` 按 `room_id` 缓存卡片，TOFU 固定首次见到的 `signer_pubkey`/`sig_algo`（变化返回 `HostKeyChanged`），超过 6 秒（`LOBBY_ANNOUNCE_TTL_MS = 6000`）未刷新自动过期移除，`list` 按房间名/`room_id` 排序，`remove` 用于房间关闭本地清理；UDP 端口常量 `LOBBY_DISCOVERY_PORT = 8767`；
  - 边界：纯离线模块，不绑定 UDP 端口、不实际收发广播；房间名/网络模式/棋盘/tick/是否需要口令由调用方通过 `LobbySummaryParams` 注入，不发送/加密消息，不处理 `bye`/`ping`/`pong`；
  - 测试覆盖公开房摘要字段与 `lobby_query`/`lobby_announce` JSON 形状/往返、私人/隐藏/热点混合房不广播不应答、Ed25519/SM2 签验与字段/签名/公钥/算法篡改拒绝、摘要字段校验、监听目录 TOFU 固定与过期/移除、周期广播节拍、人数与房间名裁剪共 8 个。
- `lobby_countdown`：等待大厅倒计时冻结/恢复与 `auto_start_*` 广播接线（纯离线）：
  - `ProtocolMessage` 新增 `auto_start_countdown`（`AutoStartCountdown { seconds, start_at_ms }`）、`auto_start_cancelled`（`AutoStartCancelled { reason }`）、`auto_start_paused`（`AutoStartPaused { reason, remaining_ms }`，`reason` 为新枚举 `AutoStartPauseReason::{HostDisconnected("host_disconnected"), HostConfirmDialog("host_confirm_dialog")}`）、`auto_start_resumed`（`AutoStartResumed { remaining_ms }`）、`auto_start_skip`（`AutoStartSkip { reason: "host_skip_countdown" }`，C→H，仅房主）；
  - `Lobby` 倒计时结构扩展为 `Countdown { start_at_ms, paused: Option<CountdownPause { reason, remaining_ms }> }`，`LobbyEvent` 新增 `AutoStartPaused`/`AutoStartResumed`，`LobbyError` 新增 `HostUnavailable("host_unavailable")`；新增 `Lobby::countdown_paused`/`host_frozen`/`countdown_pause`/`host_open_confirm_dialog(actor, now_ms)`/`host_close_confirm_dialog(actor, now_ms)`；
  - 房主掉线（`Lobby::player_disconnected(1, now)`）倒计时期间冻结剩余毫秒并置 `HostDisconnected` 暂停态（不取消），冻结期间 `join_human`/`join_spectator`/`spectator_reconnected`/`spectator_disconnected`/`switch_spectator_to_player` 返回 `host_unavailable`（R201）；房主重连（`player_reconnected(1, now)`）广播 `auto_start_resumed(remaining_ms)` 并从 `now + remaining_ms` 继续；房主离线期间 `maybe_arm_countdown` 不启动新倒计时；冻结期间既有在线成员掉线仍按既有规则取消倒计时；
  - 房主打开“立即开始”二次确认弹窗 → 暂停倒计时并广播 `auto_start_paused(reason="host_confirm_dialog", remaining_ms)`（非房主 `not_host`、无倒计时 `not_in_countdown`、重复打开幂等）；关闭弹窗 → `auto_start_resumed(remaining_ms)` 从剩余毫秒继续；打开“邀请/更多 ⋯”层仍走 `cancel_countdown(HostMenuOpened)`（会清空暂停态）；暂停期间 `tick` 倒点不到期；
  - `lobby_countdown` 模块提供 `lobby_event_to_message`/`countdown_messages`（把 `LobbyEvent` 映射为线协议广播消息，其他事件返回 `None`）、`host_open_skip_dialog`/`host_close_skip_dialog`（房主动作）、`handle_auto_start_skip(&mut Lobby, actor_pid, &AutoStartSkip)`（非房主 `not_host`、非等待大厅 `not_in_lobby`、不在倒计时 `not_in_countdown`、门禁已变化 `start_requirements_unmet` 且倒计时保留，否则立即开始 `HostInstantStart` 并结束倒计时）、`is_host_cancel_reason`/`is_host_disconnected_pause`；
  - 边界：不发送/加密消息、不管理房主掉线超时计时器（超时由上层按房主掉线规则处理）、不构造 `start` 消息本体、不处理界面弹层；
  - 测试覆盖事件→线协议映射顺序与 JSON 形状/往返、确认弹窗暂停/幂等/冻结 tick/关闭恢复剩余毫秒/到点自动开始/无倒计时与权限错误及暂停期间取消、房主掉线冻结与重连恢复及冻结期间加入被拒（`host_unavailable`）、冻结期间观众重连与转玩家被拒及重连后恢复、房主冻结后成员掉线取消且房主离线阻止重排、`auto_start_skip` 非房主/不在倒计时/门禁不满足/成功立即开始（共 6 个），另有 `messages` 1 个五类消息 JSON 形状与往返测试。
- `settle`：对局结算 `end` 与房间销毁 `room_closing` 离线规则（纯离线，无时钟）：
  - `ProtocolMessage` 新增 `end`（`EndMessage { match_id, round_no, series_id?, series_round_no, outcome, winner?, scores[], reason, forfeited_by[], series_complete, series_status, series_aborted_reason?, series_winner?, series_score[], withdrawn[], total_frames, chat_log_sha256 }`，`EndReason::{Normal, TimeUp, BoardFull, DisconnectForfeit, VoluntaryForfeit, HostDisbanded, LastPlayerRemaining, Aborted}`、`EndOutcome::{Win, Draw, Aborted}`）与 `room_closing`（`RoomClosing { reason, room_id, nonce }`，`RoomClosingReason::{HostClosed, HostDisbanded, Aborted, HostDisconnectForfeit, HostLobbyTimeout}`，附 `host_closed/host_disbanded/aborted/host_disconnect_forfeit/host_lobby_timeout` 构造器）；
  - `settle_match(&SettleInput, EndReason)`：`normal`/`time_up`/`board_full`/`last_player_remaining` 只把“仍在房且未判负”的玩家（含已死亡）交给工作区内 `snake-core` 的统一 `decide`（`normal` 含 0 存活同 tick 全灭判平；唯一存活且无已死亡玩家 0 分也胜；`time_up`/`board_full` 多人存活比较所有在房未判负玩家含已死亡）；`disconnect_forfeit`/`voluntary_forfeit`/`host_disbanded` 只在其余仍存活且未判负玩家中比最高分（最高分唯一者胜、同分平局、无存活平局；已死亡者保留分数但不参与）；`aborted` 为 `outcome=aborted, winner=null`；
  - `scores[]`/`series_score[]` 按 pid 升序（pid=1 在索引 0）；`forfeited_by[]` 结算时升序去重；`series_*`/`withdrawn[]`/`total_frames`/`chat_log_sha256` 由调用方注入（系列赛积分与冠军来自 `SeriesLedger`，本模块不计算）；`SettleInput::standalone(...)` 便捷构造非系列赛输入；
  - 校验错误码：空名册 `empty_roster`、pid 重复 `duplicate_pid`、名册未按 pid 从 1 连续升序 `non_contiguous_pids`、`forfeited_by` 含名册外 pid `unknown_forfeited_pid`；
  - `closing_for_end_end_reason(reason)` / `closing_for_end(reason, room_id, nonce)`：仅 `host_disbanded` → `host_disbanded`、`aborted` → `aborted` 给出 `room_closing`；单局正常结算不销毁房间不发 `room_closing`；`disconnect_forfeit` 返回 `None`（投票判负不销毁房间；房主掉线超时由各端本地销毁，不发也不等 `room_closing`）；等待大厅“结束房间”/房主掉线超时用 `RoomClosing::host_closed`/`host_lobby_timeout`；
  - 依赖：`crates/snake-net/Cargo.toml` 新增工作区内路径依赖 `snake-core`（本项目自有 GPL-3.0 代码，无新增第三方依赖，无 GPL 兼容性风险）；
  - 边界：不计算系列赛积分/冠军/摘要落盘，不写录像，不改 `Lobby`/席位/票据，不发送消息、不执行计时器；
  - 测试覆盖正常结束统一 `decide`（含 0 分直胜/死亡最高分胜/同分平/全灭平）、`time_up`/`board_full` 多人存活含已死亡比较、`disconnect_forfeit` 剩余存活结算与平局、`host_disbanded` 系列赛字段透传、`aborted` 与 `forfeited_by` 规范化、四类输入校验错误码、`closing_for_end` 映射（共 7 个），另有 `messages` 1 个 `end`/`room_closing` 全部原因标签 JSON 形状与往返测试。
- `vote`：对局内掉线超时投票状态机（`VoteBoard`，纯离线，时间与玩家快照由调用方注入）：
  - `disconnect(target_pid, wait_ms, now_ms)` 登记掉线等待重连（等待上限由调用方按房间锁定配置传入）；等待超时或冷却期满调用 `tick(now_ms, players, frame)`：仅当前在线、未处于掉线等待中的真人（除目标外、AI 无票）进入 `eligible[]`，每轮窗口固定 20 秒（`VOTE_WINDOW_MS`）并发出 `vote_start { target_pid, vote_round, eligible, eligible_count, deadline_ms, frame, auto }`；没有任何有投票权真人时不发 `vote_start`、不冷却，保持暂停进入 `WaitingForVoter`，待有投票权真人恢复在线后自动开新一轮；
  - `vote(target_pid, voter_pid, vote_round, choice, now_ms)` 处理 `decide`：`forfeit` / `keep_waiting`；仅本轮有效 `eligible` 可投，同轮重复返回 `already_voted`、轮次不符或已结束返回 `vote_closed`、冷却期内对下一轮返回 `vote_cooldown`、非投票权人返回 `not_eligible`；判负票严格过半（`forfeit * 2 > eligible_count`）立即 `vote_result(forfeit=true, early_closed_reason="majority")` 并移除该事项；剩余 `eligible` 全部投完立即 `vote_result(forfeit=false, early_closed_reason="all_voted")` 并进入 30 秒冷却（`VOTE_COOLDOWN_MS`）；窗口到期由 `tick` 结算：未投按“继续等待”展示（`voted=false, choice=keep_waiting`）、`timed_out=true`、进入 30 秒冷却；冷却期满 `tick` 自动开启下一轮（`auto=true`，无轮数上限）；
  - `on_voter_disconnected(voter_pid, now_ms)`：窗口内任一有效投票人掉线立即从本轮 `eligible[]` 与分母剔除、其已投票作废并先广播 `vote_eligible_update { target_pid, vote_round, eligible, eligible_count, votes_received, removed_pid, reason="voter_disconnected", vote_deadline_ms }`；随后即时重算：判负严格过半 → `vote_result(forfeit=true, early_closed_reason="majority")`；剩余全投完 → `vote_result(forfeit=false, early_closed_reason="all_voted")` 并冷却；`eligible` 清空 → `vote_result(forfeit=false, early_closed_reason="no_valid_voter")`、不冷却且事项保留（保持暂停），待有投票权真人恢复在线后自动开新一轮；被剔除者本轮重连不回当前轮，下一轮起才可参与；
  - 多人同时掉线各事项独立计时/投票/冷却（`pending_targets()`、`view(target_pid)`、`paused()`）；掉线者重连调用 `reconnected(target_pid)` 自动关闭该事项并取消其冷却/待开启投票，不影响其他事项当前轮 `eligible[]` 与截止时间；
  - `VoteResult` 含 `votes[{voter_pid, alive, choice, voted}]`（死亡真人投票权与存活者等权）、`eligible/eligible_count`、`removed_voters[]`、`forfeit/timed_out/early_closed_reason/cooldown_until_ms`；`ProtocolMessage` 新增 `vote_start`/`vote_eligible_update`/`vote_result`；
  - 边界：只维护投票状态与消息体，不执行 `player_forfeit`/`resumed` 广播与结算、不管理 `paused.pending[]`、不做中继同意暂停计时冻结（冻结期间调用方不推进时间/不 `tick`）、不落盘、不做传输；测试覆盖单人严格过半与校验错误码、严格过半/全投完/冷却自动轮次、到期未投按继续等待、投票人掉线剔票重算、无有效投票人保持暂停与恢复自动开轮、多人独立事项与被剔除者下一轮才参与、初始无真人投票者无限等待（共 7 个），另有 `messages` 1 个三类投票消息 JSON 形状/往返测试。
- `session`：房间会话层（`RoomSession`，把 `admission` 接入握手认证产物 `AuthenticatedIdentity` 与 `Lobby`，纯离线）：
  - `admit_hello(identity, from_lobby_card, now_ms)`：先尝试 `rejoin_token` 原席恢复——令牌存在且 `device_id` 一致、原席位仍在且当前离线时恢复原席：玩家调用 `Lobby::player_reconnected` 恢复原 `pid`/昵称/席位（系列赛锁定期间也可回原席，隐藏房无需新票）；观众调用 `Lobby::spectator_reconnected` 恢复原 `sid`/昵称/席位（即使本局已开局且 `allow_midgame_spectate=false`，原在房观众掉线后仍可在本局结束前凭令牌恢复）；原席位已在线时返回 `role_already_active`；令牌指向的席位已不存在（如被强制释放/观众退出）则作废该令牌并按新成员处理；其他无效/伪造/换设备令牌同样按新成员处理。新成员再按角色做大厅预检（对局中拒绝新玩家 `game_in_progress`、系列赛锁定 `series_locked`、同设备同角色 `role_already_active`、席满 `room_full`；对局中且关闭中途观战时新观众 `spectate_disabled`），调用 `RoomAdmission::verify_join` 校验 6 位码/邀请票据并 `commit_join` 消耗一次性票据，最后写入 `Lobby` 返回 `JoinGrant`（pid/sid、重名后的昵称、可见性、`LobbyEvent`、新玩家/新观众签发的 `rejoin_token`）；失败尝试不消耗票据、不改动大厅；
  - `leave_spectator(sid, now_ms)`：观众主动退出/被踢时移除观战席并同步作废其观战 `rejoin_token`；
  - `switch_spectator_to_player(identity, invite_ticket, now_ms)`：按已认证观众 `device_id` 找到观战席；先查同设备是否已持任一玩家席位（命中 `role_already_active` 且不消耗票据），再查阶段/系列赛锁/席位，隐藏房必须提交一次性玩家票据（缺失 `invite_required`、已用 `invite_used`），普通房无票直接通过；全部通过后才消耗票据并转职，作废旧观战令牌、为玩家席位签发新 `rejoin_token` 并随 `SwitchGrant` 返回；
  - `requester_for` 由 `device_id` 判定在房成员/房主；`issue_invite` / `issue_invite_for` 自动取大厅当前阶段作为“是否对局中”，委托准入门控与 5 秒频控（房主豁免）；
  - 口径：本层不解析 JSON、不验签 PoP、不校验 `psk_proof`，调用前必须先完成握手或 `switch_role` 口令认证；新玩家/新观众入房均签发 `rejoin_token` 并随 `welcome` 下发，原席重连沿用原令牌；观众主动退出或转职时旧观战令牌立即作废；`spectator_restored` 线协议消息与房主提前释放观众的令牌保留/等待队列尚未生成；
  - 测试覆盖公开/私人码与大厅卡片、隐藏房一次性票据与失败不消耗、隐藏房观战票据复用/转职票据缺失/已用、普通房无票转职、同设备冲突先于票据检查且不消耗、阶段/系列赛/容量/重复角色门禁、权限矩阵与频控、关闭成员邀请，以及玩家新入房签发令牌/隐藏房原席恢复（含系列赛锁定与保留席位）、换设备或伪造令牌按新成员处理、在线重复令牌拒绝、强释后旧令牌作废并重签、观众新入房签发令牌与关闭中途观战时原席恢复、在线观众重复令牌拒绝与退出作废、转职轮换令牌（共 15 个）。

## 待办

- 完成 P1 剩余打磨与用户验收（截图人工通关、Windows 便携包/MSIX 打包、商店素材与隐私政策）
- P2 续：`snake-net` 真实传输层（QUIC/TLS 或国密通道）、投票状态机与 `PauseCoordinator` 会话层接线（投票状态机、`player_forfeit` 判负、`end`/`room_closing` 结算离线规则、`start`/`return_lobby`/`new_series` 消息组装已实现，`paused/resumed` 消息与中继暂停冻结已实现）、系列赛账本接入开局/席位锁与摘要落盘（`series` 离线计分规则已实现、强制释放保留席位 `seat_released` 与系列赛 `withdrawn` 标记联动已实现、唯一有资格者 30 秒选择流程 `series_choice`（`series_last_choice_req`/`series_last_choice`/`series_last_choice_result`/`series_finished`、超时与掉线房主例外）已实现、`state`/`input` 线协议消息与 `InputGate` 输入校验离线规则已实现，待接入 `Lobby`/计时器、每 tick 广播与 `Game::queue_input` 发送/接收层）、聊天录像落盘与发送层实际对接（限流/去重/频道投递、大厅 40 条缓冲与 `chat_log_full`/`chat_sha256` 离线规则已实现）；`welcome`/`room_config` 发送接入与 `release_spectator` 会话层权限接线（`release_spectator` 令牌保留、观众离席与 `spectator_queue` 离线规则已实现）；踢人/拉黑/解封离线协调器已实现（`kick`：拉黑名单、确认清单、同设备联动与 `unban` 准入判定），待接入 `Lobby` 成员列表/观战席计数/票据、`PauseCoordinator.pending` 移除、`use_release_spectator` 与发送层；`lobby_countdown` 倒计时冻结/恢复与 `auto_start_*` 广播消息映射/房主确认弹窗/`auto_start_skip` 已实现，待接入房间计时器与发送层（`ready`/`members_updated`/`member_switched`/`ai_*` 消息定义与大厅离线接线已由 `lobby_ops` 完成，待接入发送层；`invite_request`/`invite_issued`/`error` 消息定义与邀请请求/签发离线接线已由 `invite_flow` 完成，待接入发送层与口令密文/二维码生成；`decide` 上行消息定义与投票/暂停事件离线接线已由 `decide_flow` 完成，待接入发送层与对局 tick 驱动；`switch_role`/`switch_rejected` 消息定义与观众转玩家离线接线已由 `switch_flow` 完成，待接入连接层口令复核（`psk_proof`）与发送层；`join_rejected` 已在握手层定义（`HandshakeMessage::JoinRejected`）；`lobby_query`/`lobby_announce` 与公开房间摘要签名/广播节拍/监听列表已由 `lobby_discover` 完成，待接入 UDP 实际收发层；`ping`/`pong` 心跳保活监视（1 秒/次、3 秒超时、RTT）与 `bye` 语义分类已由 `heartbeat` 完成，待接入真实连接收发与各协调器/大厅分派）；`peerlink` 远程组网层（中继同意问答/拒答名单/30 秒超时/暂停恢复离线状态机已实现）；身份存储接入桌面客户端数据目录；联机 GUI 接入；Android 客户端；Web 本地试玩
- Microsoft Partner Center 个人账号注册与名称预留
- TapTap 开发者实名与资质准备
- Steam 暂缓（保留归档）
- 不接入任何商店 SDK（能力直接内置客户端）；后续每新增依赖/素材必须做 GPL-3.0 兼容性审计

## 目录说明

- `crates/snake-core`：规则、棋盘、确定性 RNG、回放事件模型
- `crates/snake-ai`：三档 AI
- `crates/peerlink`：自研远程组网层
- `crates/snake-net`：房间协议、握手与房间状态机
- `crates/snake-gui`：纯 Rust 原生 GUI 与四主题界面
- `apps/snake-desktop`：桌面入口（可执行文件 `snake`）
- `apps/snake-android` / `apps/snake-web`：后续平台入口占位
- `assets/`：图标、主题、棋盘与音效素材；`assets/store/` 商店素材
- `docs/`：需求、架构、协议、测试与发布文档；`docs/publishing/` 发布准备
- `scripts/`：构建、打包、签名、发布脚本
- `steam/`：Steamworks 适配层与配置（暂缓，保留）
- `third_party/licenses/`：第三方开源许可


## 开源许可证

- 本项目采用 **GNU General Public License v3.0（GPL-3.0）**，完整条款见根目录 [LICENSE](LICENSE)。
- 所有衍生作品在分发时必须以 GPL-3.0 开源，并提供对应源码。
- 第三方依赖与素材的许可证需在发布前审计，相关记录放在 `third_party/licenses/`。

