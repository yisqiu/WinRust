# Rust Explorer 线条回归

改动 Rust Explorer 界面后，在 Windows 交互桌面运行全组合检测，并将报告路径和结果写进验收记录。指定候选 release 的绝对路径。测试使用独立配置，结束后关闭测试窗口。

    pwsh -NoProfile -File scripts/ui-qa/verify-line-matrix.ps1 -Exe 'C:\path\to\rust-explorer.exe' -OutputDirectory 'C:\path\to\qa-output'

检查 324 个组合，覆盖 3/5/20 个中间栏条目、24/64/240 DIP 栏宽、16/32 DIP 图标、还原/最大化/980 像素窗口、左右激活，以及静止、移出悬停和拖动后静止。输出包括 matrix.csv、summary.txt、matrix-montage.png 和逐组截图。验收要求全部通过、异常线为零，并覆盖 20 行出现滚动条的状态。

单次诊断可运行 scan-explorer-lines.ps1。使用 -Probe 可在独立测试窗口改变列宽，检查线条是否随原生 ListView 列边界移动。
