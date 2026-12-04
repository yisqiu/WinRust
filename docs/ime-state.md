# WinRust 输入法状态接口 v1

topbar 在 Windows 输入指示的模式回调到达后发布状态。发布线程空闲时等待 Windows 消息。本机 Windows 11 x64 上已用豆包输入法验证记事本、Windows Terminal 的 XAML 输入框和 Chrome。

## 共享内存

名称为 `Local\WinRustImeState`，大小为 240 字节，按 `#[repr(C)]` 的 8 字节对齐布局。读取进程以 `FILE_MAP_READ` 打开并映射 240 字节。`Local\` 将对象限定在当前 Windows 会话。整数和 UTF-16 字符使用小端字节序。

| 偏移 | 字段 | 类型 | 含义 |
|---:|---|---|---|
| 0 | `magic` | `u32` | 固定 `0x53454D49`，字节为 `IMES` |
| 4 | `version` | `u32` | 固定 `1` |
| 8 | `seq` | `u32` | 写入期间为奇数，提交后为偶数，按 `u32` 回绕 |
| 12 | `state` | `i32` | `1` 中文、`0` 英文、`-1` 未知 |
| 16 | `hkl` | `u64` | 前台布局的 Windows HKL 值，扩展为 64 位 |
| 24 | `fg_hwnd` | `u64` | 前台顶层窗口句柄 |
| 32 | `fg_pid` | `u32` | 前台进程 ID |
| 36 | `reserved` | `u32` | 对齐填充，当前为零 |
| 40 | `updated_tick` | `u64` | 提交快照时的 `GetTickCount64()` 毫秒值 |
| 48 | `ime_name` | `[u16; 64]` | 输入法名称，UTF-16，遇零结束 |
| 176 | `source` | `[u16; 32]` | 状态来源，UTF-16，遇零结束 |

读取前后各取一次 `seq`。两个读数相等且为偶数时，才使用已校验 `magic` 和 `version` 的快照。写入过程中的短暂冲突可以有限重试。使用状态前核对 `fg_hwnd` 与当前前台窗口。发布端在模式或前台信息变化时更新，稳定状态的 `updated_tick` 可以保持较长时间。

| `source` | 含义 |
|---|---|
| `inputswitch-mode-icon` | Windows 输入指示回调返回了豆包模式图标；指纹已知时给出中或英 |
| `foreground` | 已记录新的前台窗口，正在等待可识别的模式回调 |
| `inputswitch-unknown` | 收到了输入指示回调，当前模式缺少已验证的识别信号 |
| `keyboard-layout` | 直接识别到英语（美国）键盘布局 |
| `unavailable` | 命令行查询时没有可读取的 v1 映射或完整快照 |

豆包识别使用 Windows 回调传来的图标句柄。识别范围是本机验收过的豆包图标指纹。输入法或系统更新后遇到不同图标，`state` 返回 `-1`。首次订阅或前台切换后，也可能暂时读到 `-1`，直至系统提供可识别的模式回调。

## Rust 读取示例

以下是核心读取逻辑，包含完整的内存布局。实际打开映射和清理句柄可参考 [可独立运行的只读示例](../plugins/topbar/examples/ime-state-reader.rs)。

```rust
use std::sync::atomic::{AtomicI32, AtomicU16, AtomicU32, AtomicU64, Ordering::SeqCst};

#[repr(C)]
struct ImeStateV1 {
    magic: AtomicU32,
    version: AtomicU32,
    seq: AtomicU32,
    state: AtomicI32,
    hkl: AtomicU64,
    fg_hwnd: AtomicU64,
    fg_pid: AtomicU32,
    reserved: AtomicU32,
    updated_tick: AtomicU64,
    ime_name: [AtomicU16; 64],
    source: [AtomicU16; 32],
}

fn read_mode(mapped: &ImeStateV1) -> Option<(u64, i32)> {
    for _ in 0..8 {
        let before = mapped.seq.load(SeqCst);
        if before & 1 != 0 { continue; }
        let magic = mapped.magic.load(SeqCst);
        let version = mapped.version.load(SeqCst);
        let hwnd = mapped.fg_hwnd.load(SeqCst);
        let state = mapped.state.load(SeqCst);
        if mapped.seq.load(SeqCst) == before && magic == 0x53454D49 && version == 1 {
            return Some((hwnd, state));
        }
    }
    None
}
```

## 命令行

```powershell
& 'C:\Program Files\topbar\topbar.exe' --ime-state | ConvertFrom-Json
```

原始输出是一行 JSON。此命令只读取共享内存并返回。

Windows 通过系统输入指示接收 IME 模式图标。当前实现把 InputSwitch 回调隔离到独立线程。 [Microsoft IME 要求](https://learn.microsoft.com/en-us/windows/apps/develop/input/input-method-editor-requirements) · [InputSwitch ABI 研究](https://valinet.ro/2021/11/18/Functional-Windows-10-flyouts-on-Windows-11.html)
