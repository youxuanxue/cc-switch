---
name: wechat-multiopen
description: >-
  Stable macOS WeChat multi-open workflow using cloned apps with distinct bundle IDs and containers. Use for 微信多开/双开, second WeChat account, clone rebuilds, or explaining why open -n/HOME isolation fails.
---

# 微信稳定多开（sandboxed WeChat 4.x）

一台 Mac 同时登录多个微信号，互不影响。**不是** `open -n` 那种「骗系统多开」（微信 4.x 会单实例
检测、抢登录、共用同一沙盒容器导致互相挤下线），而是造一个 **bundle id 不同的真·独立 App**，系统层
面就是两个程序，各自独立沙盒容器 = 登录态/聊天记录物理隔离、可长期共存。

## 关键事实（先读，省得走弯路）

- 本机微信是 **沙盒版 4.x**（带 hardened runtime + app-sandbox entitlement，数据在
  `~/Library/Containers/com.tencent.xinWeChat`）。
- 沙盒容器路径由系统 **按 bundle id 解析**，**不认 `$HOME`**：所以 `HOME=… open -n WeChat.app`
  并不能隔离数据，两个实例仍共用同一登录态。
- 因此唯一稳定方案 = **复制 App → 改 bundle id → ad-hoc 重签**。新 bundle id ⇒ 全新沙盒容器
  `~/Library/Containers/com.tencent.xinWeChat.<suffix>` ⇒ 独立登录。

## 怎么做（全部走脚本，不要手敲）

一次性把脚本装进 `~/.local/bin`，然后用 `wechat-clone` 造实例：

```bash
scripts/wechat-multiopen-install      # 安装 wechat-clone / wechat-multiopen-install 到 ~/.local/bin
wechat-clone Mia                       # 造 /Applications/微信Mia.app（NAME 默认 Mia）
open "/Applications/微信Mia.app"        # 启动，扫码登录第二个号
```

主号照常开 `/Applications/WeChat.app`，第二号开 `/Applications/微信<NAME>.app`，两号长期同时在线。
再要第三个号：`wechat-clone Bob` 即可。

## 脚本职责（机械化部分，模型不要复述步骤、直接调用）

| 脚本 | 职责 |
| --- | --- |
| `scripts/wechat-clone [NAME]` | 复制主微信 → 改 `CFBundleIdentifier` + Info.plist 显示名 → 改各 `*.lproj/InfoPlist.strings` 本地化显示名（否则 Finder/Dock/菜单栏仍显示「微信」，与主号无法区分）→ `codesign --force --deep --sign -` ad-hoc 重签 → `--verify` 校验。**幂等**：重复运行=用当前主微信版本重建。bundle id 后缀由 NAME 确定性派生（小写+去非字母数字）。 |
| `scripts/wechat-multiopen-install` | 把上面两个脚本以 copies（非 symlink）装到 `~/.local/bin`，自定位、可重复刷新。 |

## 升级维护（反直觉点，必看）

主微信**自动更新到新版后，克隆实例不会跟着更新**（版本会落后）。届时重跑 `wechat-clone <NAME>`
即用新版重建——**登录态在独立沙盒容器里，不会丢**。这是这套方案唯一需要人工触发的环节。

## 显示名为什么要改 InfoPlist.strings（踩坑记录）

只改 Info.plist 的 `CFBundleName`/`CFBundleDisplayName` **不够**：微信每个语言 `*.lproj/InfoPlist.strings`
里写死了 `CFBundleDisplayName = 微信`，本地化值**优先级高于** Info.plist，于是中文系统下 Finder/Dock/
菜单栏照样显示「微信」，与主号无法区分。所以 `wechat-clone` 逐个 lproj 把显示名同步成「微信<NAME>」。
这些 strings 是 OpenStep 旧式格式、`plutil` 无法原格式回写，先 `plutil -convert binary1` 再 `-replace`。

## 重签为什么不动 entitlements（踩坑记录）

重签用 `codesign --force --deep --sign -` **保留原内嵌 entitlements**，刻意**不**用 `--entitlements`
覆盖 `application-identifier` / `application-groups`。微信 App 内嵌几十个 helper / XPC，若把主 App 的
app-group 改成新 id，而内嵌 helper 仍引用旧 group，会因 group 不匹配崩溃。换 bundle id 拿独立容器
已足够隔离登录，app-group 共享无害，故保持不动是最稳的路径。
