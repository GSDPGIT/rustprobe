# RustProbe Flagship (`web-theme`)

RustProbe 旗舰内置默认主题：基于 **Preact + Tailwind CSS v4 + 零依赖原生 SVG 联动图表引擎** 打造，兼具 Apple / Linear / Vercel 级材质美学与极致轻量化体积。

## 皮肤库

默认皮肤仍为精密刻度（`s317`）。页面顶部的调色板可以搜索、切换全部 19 套皮肤。管理端可在主题配置中选择全站默认布局。每套均支持亮色和暗色。

| 布局 ID | 皮肤 | 形式 |
| --- | --- | --- |
| `s701` | 潮汐 Estuary | 海松青双列，横向资源刻度和延迟折线 |
| `s702` | 日晷 Meridian | 暖白三列，半圆表盘 |
| `s703` | 星轨 Parallax | 深空蓝双列，环形用量仪表 |
| `s704` | 版式 Folio | 朱砂红宽行，同屏对照设备、资源和链路 |
| `s705` | 林间 Canopy | 月桂绿三列，四格点阵指标 |

预览可在页面 URL 指定 `?layout=s701&mode=light` 或 `?layout=s703&mode=dark`。既有皮肤 ID 和旧的布局映射仍受支持。

## 核心特性

- **零闪白（Zero-FOUC）与三态主题切换**：支持亮色 / 暗色（曜石黑 `oklch(0.135 0.008 265)`） / 跟随系统三态平滑切换（`startViewTransition`）。
- **五种视图**：
  1. **灵动卡片 (`grid`)**：Bento 卡片、`public_remark` 胶囊拆分、双段缓存内存条、CPU 温度徽章、30 天 SLA 状态柱与汇率折算剩余价值。
  2. **紧凑横条 (`compact`)**：高密度单行/双行灵动横条，专为多机集群与移动端优化。
  3. **极客表格 (`table`)**：GPU `transform: scaleX()` 合成层进度条、表头排序、点击平滑展开内联遥测摘要。
  4. **三网延迟矩阵 (`matrix`)**：色阶热力矩阵，支持 HTTP 状态码与 HTTPS TLS 证书到期天数预警。
  5. **地图 (`map`)**：按地区查看节点分布和流量。
- **零依赖联动时序图表 (`TelemetryPlots.tsx`)**：CPU（含峰值与 `cpu_steal`）/ 内存 / 对数吞吐网速 / 磁盘读写 I/O 四图全局十字准星联动，以及多彩 OKLCH 三网延迟与珊瑚红丢包柱状图（含 Hampel 离群尖峰平滑滤波）。

## 开发与构建

```bash
npm install
npm test
npm run build
```
