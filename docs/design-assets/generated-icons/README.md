# wswitch 生图图标集

日期：2026-10-30。用户要求用生图生成图标集，包含默认与选中两态，裁切后接入。

## 产物

- [原始透明图标集](sources/icon-sheet.png)：内置 imagegen 生成，1122×1402，RGBA。
- [最终提示词](sources/prompt.md)：4 列 × 5 行，每行两组默认/选中配对，无标签和底座。
- [裁切预览](crop-preview.png)：20 枚图标的大图及 20px 预览，属于素材检查图，不是应用运行截图。
- [裁切记录](crops.json)：原始区域、有效边界、保留的全部主体组件、尺寸与处理方法。
- 运行素材：`src/assets/icons/{name}-{default|selected}.png`，每枚 128×128 透明画布，主体最长边 104px。
- 可复现裁切脚本：`scripts/crop_icons.py`，使用已有 Pillow，不给应用增加依赖。

## 图标与用途

| 名称 | 用途 |
|---|---|
| codex | Codex 导航、ChatGPT 账号连接入口、空状态 |
| google | Antigravity 导航、账号连接入口、空状态 |
| claude | Claude 导航、账号连接入口、空状态 |
| settings | 设置导航 |
| brand | wswitch 品牌标记 |
| refresh | 刷新额度 |
| clock | 预热与时间输入 |
| check | 当前账号状态 |
| warning | 额度查询失败 |
| close | 用量弹窗关闭 |

默认为石板灰，选中为蓝色；采用相同图形与透明画布。侧栏根据真实 active 状态切换 PNG；可点击图标悬停时显示蓝色；品牌默认采用蓝色。侧栏仍为浅蓝圆角选中底，不加左边框。checkbox、开关和下拉箭头仍由 CSS 绘制，属于控件自身状态。

## 裁切与完整性检查

逐网格分离图标，使用 alpha≥192 识别主体，保留面积≥64 的**全部**连通部分，再保留其周边 2px 的原始抗锯齿透明边缘，去除透明杂点。没有重新描绘或替换生图内容。

已在白底预览中逐枚检查主体和小尺寸辨识度。两态保留的组件数一致：Codex 3、品牌 4、刷新 2、时钟 2、警告 3；没有只取最大连通块。每枚 alpha 范围均为 0–255，四角全透明；无白底或伪棋盘格。统一画布、有效占比和居中，不直接使用原图中的不同留白。

## 接入与验证

`src/app.js` 的图标函数统一引用成对 PNG，`src/index.html` 的固定入口经 `data-icon` 接入。已移除界面图标的内联 SVG。图标宽高由原组件控制，按钮语义和点击范围保留；装饰图像使用空 alt 和 aria-hidden。

13 项前端回归及本地 Tauri 构建通过。素材检查没有操作浏览器或截图应用，运行视觉仍待用户查看。详细验证见 [验证记录](../../validation/2026-10-30-generated-icons.md)。

## 独立用量统计入口

2026-10-30 增加 `usage-default.png` / `usage-selected.png`，保持灰色/蓝色两态的同组语言。原图：[sources/usage-sheet.png](sources/usage-sheet.png)，提示词：[sources/usage-prompt.md](sources/usage-prompt.md)，裁切记录：[usage-crops.json](usage-crops.json)，检查图：[usage-preview.png](usage-preview.png)。使用 `scripts/crop_usage_icon.py` 复用相同 alpha 裁切规则，完整保留三根分离柱形；透明画布 128×128、主体最长边 104px。图标集现为 11 类、22 枚。

## 状态栏与顶部预警 HUD 图标

2026-12-18 增加 6 组两态透明图标（`eye` / `eye-off` / `bolt` / `search` / `external-link` / `sort`，128×128 RGBA，主体最长边 104px）及 `minimal` 样式托盘单色剪影 `src-tauri/icons/menubar.png`（44×44 RGBA，主体最长边 34px）。原图：[sources/statusbar-sheet.png](sources/statusbar-sheet.png)、[sources/menubar-source.png](sources/menubar-source.png)，裁切记录：[statusbar-crops.json](statusbar-crops.json)，检查图：[statusbar-preview.png](statusbar-preview.png)，脚本：`scripts/crop_statusbar_icons.py`。图标集现为 17 类、34 枚（另加 1 枚菜单栏剪影）。
