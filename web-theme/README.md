# RustProbe Flagship (`web-theme`)

RustProbe 旗舰内置默认主题：基于 **Preact + Tailwind CSS v4 + 零依赖原生 SVG 联动图表引擎** 打造，兼具 Apple / Linear / Vercel 级材质美学与极致轻量化体积。

## 核心特性

- **零闪白（Zero-FOUC）与三态主题切换**：支持亮色 / 暗色（曜石黑 `oklch(0.135 0.008 265)`） / 跟随系统三态平滑切换（`startViewTransition`）。
- **四视图合一**：
  1. **灵动卡片 (`grid`)**：Bento 卡片、`public_remark` 胶囊拆分、双段缓存内存条、CPU 温度徽章、30 天 SLA 状态柱与汇率折算剩余价值。
  2. **紧凑横条 (`compact`)**：高密度单行/双行灵动横条，专为多机集群与移动端优化。
  3. **极客表格 (`table`)**：GPU `transform: scaleX()` 合成层进度条、表头排序、点击平滑展开内联遥测摘要。
  4. **三网延迟矩阵 (`matrix`)**：色阶热力矩阵，支持 HTTP 状态码与 HTTPS TLS 证书到期天数预警。
- **零依赖联动时序图表 (`Charts.tsx`)**：CPU（含峰值与 `cpu_steal`）/ 内存 / 对数吞吐网速 / 磁盘读写 I/O 四图全局十字准星联动，以及多彩 OKLCH 三网延迟与珊瑚红丢包柱状图（含 Hampel 离群尖峰平滑滤波）。

## 开发与构建

```bash
npm install
npm test
npm run build
```
