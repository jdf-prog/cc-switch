# CC Switch Personal · Claude 订阅自动切换

## 使用

1. 退出正在运行的其他 CC Switch 实例。个人版有独立的应用标识，但默认与原版共用 `~/.cc-switch` 和 Claude Code 的默认登录。避免两个实例同时写入。
2. 打开「授权中心」，在 Claude 区域通过 Claude Code 登录自己的账号。每次授权前核对浏览器里的邮箱和组织。保留「自动查询额度」开启。
3. 在 Claude Code 的直连模式下，确认至少两张官方卡分别绑定不同账号。缺少卡片时添加 Claude Official，并选择对应账号。手动启用其中一张，核对卡片上的账号和额度。选择「跟随 Claude Code 登录」的卡片不会参与。
4. 返回「授权中心」的 Claude 区域，打开「Claude 订阅自动切换」。默认关闭。开启后约三秒进行首次检查。保持应用运行，退出或电脑休眠期间不会检查。

## 切换规则

- 默认每 5 分钟检查一次，可以选择 10、15 或 30 分钟。默认已用额度阈值为 100%，也可选 80%、90%、95%。查询耗时、休眠和系统调度可能延后检查。
- 只看 5 小时和 7 天共享额度，以服务端返回的有效窗口中使用率较高者为准。任一窗口达到阈值才查其他已绑定账号，优先选择最大使用率最低的可用账号。相同账号只查询一次。路由模式、第三方卡片、登录身份不一致或没有可靠数据时不切换。
- 切卡前重新读取登录和卡片状态。切卡通过原项目的供应商切换命令执行，会更换 Claude Code 的默认登录及相应卡片配置，可能影响正在运行的会话并断开 Remote Control。切换失败或无法确认目标登录时会关闭自动切换，检查后可手动重新开启。
- 设置和最近 20 次切换尝试的时间、结果保存在本机 WebView 存储中。记录不含账号、密钥或原始错误。应用内显示切换通知，菜单栏沿用项目原有的手动切卡入口。
- 关闭此开关即可停止后续自动操作。切换回原版前请彻底退出个人版。直接安装上游更新可能覆盖定制功能。

## macOS 本地构建

使用仓库指定的 Rust 和 pnpm 版本，安装依赖后运行以下命令。个人版配置会使用独立应用名和 bundle ID。

```sh
pnpm install --frozen-lockfile
pnpm exec vitest run src/lib/claudeRotation.test.ts tests/components/ClaudeRotation.test.tsx
pnpm exec tsc --noEmit
pnpm exec tauri build --bundles app --config src-tauri/tauri.personal.conf.json
```

本地构建不含上游开发者签名和 Apple 公证。不要在仓库中提交真实凭据、配置数据库或账号目录。
