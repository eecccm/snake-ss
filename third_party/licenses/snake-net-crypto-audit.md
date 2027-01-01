# snake-net 密码学依赖许可证审计（2026-12-31）

- 适用项目：`snake-ss`，整体许可证 **GPL-3.0**（GPL-3.0 兼容要求：依赖不得为 GPL 不兼容的专有/额外限制条款；宽松许可证 MIT / Apache-2.0 / BSD-3-Clause 均可与 GPL-3.0 组合分发）。
- 审计范围：`crates/snake-net/Cargo.toml` 新增的密码学直接依赖及其传递依赖（`cargo tree -p snake-net -e normal` 与 `cargo metadata --locked`）。

## 直接依赖

| crate | 版本 | 许可证 | 用途 | GPL-3.0 兼容 |
| --- | --- | --- | --- | --- |
| `ed25519-dalek` | 2.2.0 | BSD-3-Clause | 标准套件设备签名/PoP 验签 | 是 |
| `sm2` | 0.14.0 | Apache-2.0 OR MIT | 国密套件设备签名/PoP 验签 | 是 |
| `sm3` | 0.5.0 | MIT OR Apache-2.0 | 国密 HKDF 摘要 | 是 |
| `argon2` | 0.5.3 | MIT OR Apache-2.0 | 标准套件 PSK 确认值派生 | 是 |
| `hkdf` | 0.13.0 | MIT OR Apache-2.0 | 国密套件 PSK 确认值派生 | 是 |
| `subtle` | 2.6.1 | BSD-3-Clause | PSK 确认值恒定时间比较 | 是 |
| `getrandom` | 0.3.4 | MIT OR Apache-2.0 | 系统 CSPRNG 生成密钥/nonce 熵 | 是 |

## 传递依赖

`cargo metadata` 列出的全部传递依赖均为宽松许可证（MIT OR Apache-2.0、BSD-3-Clause、BSD-1-Clause、Unlicense OR MIT 等），全部与 GPL-3.0 兼容：

- `curve25519-dalek` 4.1.4（BSD-3-Clause）
- `ed25519` 2.2.3（Apache-2.0 OR MIT）
- `elliptic-curve` 0.14.3、`primefield` 0.14.0、`primeorder` 0.14.0、`sec1` 0.8.1、`rfc6979` 0.6.0、`hmac` 0.13.0、`signature` 2.2.0 / 3.0.0、`zeroize` 1.9.2（MIT OR Apache-2.0 / Apache-2.0 OR MIT）
- `fiat-crypto` 0.2.9 / 0.3.0（MIT OR Apache-2.0 OR BSD-1-Clause）
- `blake2` 0.10.6、`password-hash` 0.5.0、`digest` 0.10.7 / 0.11.3、`block-buffer` 0.10.4 / 0.12.3、`crypto-common` 0.1.7 / 0.2.2、`sha2` 0.10.9（MIT OR Apache-2.0）
- `r-efi` 5.3.0 / 7.2.0（MIT OR Apache-2.0 OR LGPL-2.1-or-later；可选用 MIT/Apache-2.0，兼容 GPL-3.0）
- `wasi` 0.11.1 / `wasip2` 1.0.4（Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT；LLVM 例外与 GPL-3.0 兼容）
- `unicode-ident` 1.0.27（(MIT OR Apache-2.0) AND Unicode-3.0；Unicode 数据许可证兼容）
- 其余工具/平台依赖（`cfg-if`、`libc`、`syn`、`quote`、`proc-macro2`、`typenum`、`getrandom` 0.2/0.4、`rand_core` 0.6/0.10、`der` 0.7/0.8、`pkcs8` 0.10/0.11、`spki` 0.7/0.8、`base64ct`、`base16ct`、`pem-rfc7468`、`futures-*`、`serde*`、`serde_json` 等）均为 MIT / Apache-2.0 / BSD 系宽松许可。

## 结论

- 未发现 GPL-3.0 不兼容许可证（无 GPL/AGPL 传播冲突、无专有许可、无额外商业限制）。
- 本次审计仅针对 `snake-net` 新增密码学依赖；后续引入 QUIC/TLS/国密传输库或素材时须另行审计并更新本目录记录。
