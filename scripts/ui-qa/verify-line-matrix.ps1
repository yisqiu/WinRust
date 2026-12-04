
param([string]$Exe='C:\Program Files\rust-explorer\rust-explorer.exe',[string]$OutputDirectory=(Join-Path $PSScriptRoot 'G27'),[switch]$Smoke)
$ErrorActionPreference='Stop'
$candidatePath=$Exe
$matrixOutput=$OutputDirectory
. (Join-Path $PSScriptRoot 'scan-explorer-lines.ps1') -Library
$Exe=$candidatePath
$OutputDirectory=$matrixOutput
Add-Type @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class RxMatrix {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L,T,R,B; }
    [DllImport("user32")] public static extern bool PostMessage(IntPtr h,uint msg,IntPtr wp,IntPtr lp);
    [DllImport("user32")] public static extern bool ShowWindow(IntPtr h,int cmd);
    [DllImport("user32")] public static extern bool SetWindowPos(IntPtr h,IntPtr after,int x,int y,int w,int ht,uint flags);
    [DllImport("user32")] public static extern bool SetCursorPos(int x,int y);
    [DllImport("user32")] public static extern void SwitchToThisWindow(IntPtr h,bool altTab);
    [DllImport("user32")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32")] static extern IntPtr SendMessage(IntPtr h,uint msg,IntPtr wp,IntPtr lp);
    [DllImport("kernel32",SetLastError=true)] static extern IntPtr OpenProcess(uint access,bool inherit,int pid);
    [DllImport("kernel32",SetLastError=true)] static extern IntPtr VirtualAllocEx(IntPtr p,IntPtr addr,UIntPtr len,uint alloc,uint protect);
    [DllImport("kernel32")] static extern bool VirtualFreeEx(IntPtr p,IntPtr addr,UIntPtr len,uint free);
    [DllImport("kernel32")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32",SetLastError=true)] static extern bool ReadProcessMemory(IntPtr p, IntPtr from, byte[] dest,UIntPtr len,out UIntPtr read);
    public static int LastBottom(IntPtr list,int pid) {
        int count=(int)SendMessage(list,0x1004,IntPtr.Zero,IntPtr.Zero);
        if(count<=0) return 0;
        var proc=OpenProcess(0x38,false,pid);
        if(proc==IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
        try {
            var rect=VirtualAllocEx(proc,IntPtr.Zero,(UIntPtr)16,0x3000,4);
            if(rect==IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
            try {
                // LVIR_BOUNDS is zero; committed fixture memory starts zero-filled.
                if(SendMessage(list,0x100E,(IntPtr)(count-1),rect)==IntPtr.Zero) return int.MaxValue;
                var bytes=new byte[16];
                if(!ReadProcessMemory(proc,rect,bytes,(UIntPtr)16,out UIntPtr read)) throw new Win32Exception(Marshal.GetLastWin32Error());
                return BitConverter.ToInt32(bytes,12);
            } finally {VirtualFreeEx(proc,rect,UIntPtr.Zero,0x8000);}
        } finally {CloseHandle(proc);}
    }
}
"@
$null=New-Item -ItemType Directory -Path $OutputDirectory -Force
$images=Join-Path $OutputDirectory 'captures'
$null=New-Item -ItemType Directory -Path $images -Force
$trace=[Collections.Generic.List[object]]::new()
$dpiContext=[RxLines]::SetThreadDpiAwarenessContext(-4)
$qaRoot=Join-Path $env:TEMP "WinRust-line-matrix-$PID"
$null=New-Item -ItemType Directory -Path $qaRoot
function Child($parent,$class,$after=[IntPtr]::Zero){[RxLines]::FindWindowEx($parent,$after,$class,[IntPtr]::Zero)}
function Post($h,$msg,$w=0,$l=0){
    if(![RxMatrix]::PostMessage($h,$msg,[IntPtr]$w,[IntPtr]$l)){throw "Cannot post $msg to $h"}
}
function FocusTint($chrome,$root,$bmp,$dpi) {
    $r=RxRect $chrome
    $x=[int](($r.L+$r.R)/2)-$root.L
    $y=$r.T-$root.T-[int](5*$dpi/96)
    $tint=for($d=-2;$d -le 2;$d++){
        $pixel=$bmp.GetPixel($x,$y+$d)
        [int]$pixel.B-[int]$pixel.R
    }
    ($tint | Measure-Object -Maximum).Maximum
}
function ProbeLines($list,$root,$procId,$bmp) {
    $client=RxRect $list -Client
    $screen=RxRect $list
    $point=[RxLines+Point]::new()
    $null=[RxLines]::ClientToScreen($list,[ref]$point)
    $x=$point.X-$root.L
    $y=$point.Y-$root.T
    $bottom=[RxMatrix]::LastBottom($list,$procId)
    $empty=[math]::Max(0,$client.B-[math]::Max(0,$bottom))
    $lines=@()
    # Scan only spare pixels inside the client. Frame outlines and native scrollbars lie outside it.
    if($empty -ge 8 -and $client.R -ge 5) {
        $top=$y+[math]::Max($bottom+2,2)
        $lines=@([RxLines]::Scan($bmp,$x,$top,$x+$client.R,$y+$client.B-1,7))
    }
    [pscustomobject]@{
        Client=$client.R
        Column=[RxLines]::SendMessage($list,0x101D,0,0).ToInt64()
        Rows=[RxLines]::SendMessage($list,0x1004,0,0).ToInt64()
        Scroll=(($screen.R-$screen.L)-$client.R -ge 12)
        Empty=$empty
        Lines=$lines
    }
}
$counts=if($Smoke){@(3,20)}else{@(3,5,20)}
$widths=if($Smoke){@(24,240)}else{@(24,64,240)}
$sizes=if($Smoke){@(32)}else{@(16,32)}
try {
foreach($count in $counts){foreach($width in $widths){foreach($icon in $sizes){
    $profile=Join-Path $qaRoot "$count-$width-$icon"
    $cfg=Join-Path $profile 'rust-explorer'
    $left=Join-Path $profile 'Left';$right=Join-Path $profile 'Right'
    $null=New-Item -ItemType Directory -Path $cfg,$left,$right
    foreach($dir in $left,$right){[IO.File]::WriteAllText((Join-Path $dir 'one.txt'),'test')}
    @('[settings]',('"rail-width.txt" = "{0}"' -f $width),('"rail-icon.txt" = "{0}"' -f $icon)) |
        Set-Content -LiteralPath (Join-Path $cfg 'workspace.toml')
    if($count -eq 20){
        $base=2+[System.IO.DriveInfo]::GetDrives().Count
        $extra=[math]::Max(0,20-$base)
        if($extra -gt 0){
            $entries=1..$extra | ForEach-Object { @($_,0,0,"QA 目录 $_",$left) -join [char]9 }
            [IO.File]::WriteAllLines((Join-Path $cfg 'workspace-shortcuts.tsv'),[string[]]$entries)
        }
    }
    $si=[Diagnostics.ProcessStartInfo]::new($Exe)
    $si.UseShellExecute=$false;$si.Environment['APPDATA']=$profile
    foreach($arg in $left,'--right',$right){$si.ArgumentList.Add($arg)}
    $p=[Diagnostics.Process]::Start($si)
    try {
        for($i=0;$i -lt 110;$i++){
            $p.Refresh();$h=$p.MainWindowHandle
            if($h -ne [IntPtr]::Zero){break}
            Start-Sleep -Milliseconds 35
        }
        if($h -eq [IntPtr]::Zero){throw 'QA window did not start'}
        $l=Child $h 'SysListView32'
        $r=Child $h 'SysListView32' $l
        $leftChrome=Child $h 'RxChrome'
        $rightChrome=Child $h 'RxChrome' $leftChrome
        $rail=Child $h 'SysListView32' $r
        $split=Child $h 'RxSplit'
        $splitRight=Child $h 'RxSplit' $split
        for($i=0;$i -lt 70;$i++){
            $n=[RxLines]::SendMessage($rail,0x1004,0,0).ToInt64()
            if($n -ge $count -and [RxLines]::SendMessage($l,0x1004,0,0).ToInt64() -eq 1){break}
            Start-Sleep -Milliseconds 30
        }
        while($n -gt $count){$n--; $null=[RxLines]::SendMessage($rail,0x1008,[IntPtr]$n,0)}
        if($n -ne $count){throw "Could not establish $count rail items (actual $n)"}
        foreach($mode in 'restored','maximized','980px'){
            if($mode -eq 'maximized'){$null=[RxMatrix]::ShowWindow($h,3)}
            else{
                $null=[RxMatrix]::ShowWindow($h,9)
                $w=if($mode -eq '980px'){980}else{1240}
                $height=if($mode -eq '980px'){670}else{800}
                $null=[RxMatrix]::SetWindowPos($h,[IntPtr]::Zero,40,40,$w,$height,0x14)
            }
            Start-Sleep -Milliseconds 95
            foreach($active in 'left','right'){
                $target=if($active -eq 'right'){$r}else{$l}
                Post $target 7
                Post $split 0x203 1
                $idlePoint=RxRect $l
                $null=[RxMatrix]::SetCursorPos($idlePoint.L+30,$idlePoint.B-32)
                Post $split 0x2A3
                Post $splitRight 0x2A3
                Start-Sleep -Milliseconds 55
                foreach($state in 'steady','after-hover','after-drag'){
                    if($state -ne 'steady'){
                        $grip=RxRect $split
                        $sx=$grip.L+2;$sy=$grip.T+22
                        if($state -eq 'after-hover'){
                            Post $split 0x200
                            Start-Sleep -Milliseconds 22
                        }else{
                            $before=(RxRect $rail).L
                            for($attempt=0;$attempt -lt 3;$attempt++){
                                if($attempt -gt 0){[RxMatrix]::SwitchToThisWindow($h,$true)}
                                $grip=RxRect $split
                                $sx=$grip.L+2;$sy=$grip.T+22
                                if(![RxMatrix]::SetCursorPos($sx,$sy)){throw 'Cannot move pointer onto the test divider'}
                                $null=[RxLines]::SendMessage($split,0x201,1,0)
                                if(![RxMatrix]::SetCursorPos($sx+65,$sy)){throw 'Cannot move pointer during QA drag'}
                                $null=[RxLines]::SendMessage($split,0x200,1,0)
                                $null=[RxLines]::SendMessage($split,0x202,0,0)
                                if((RxRect $rail).L -gt $before+30){break}
                                Start-Sleep -Milliseconds 140
                            }
                            if((RxRect $rail).L -le $before+30){throw "Simulated splitter drag did not shift the rail ($count-$width-$icon-$mode-$active)"}
                        }
                        $idlePoint=RxRect $l
                        $null=[RxMatrix]::SetCursorPos($idlePoint.L+30,$idlePoint.B-32)
                        Post $split 0x2A3
                        Post $splitRight 0x2A3
                        Start-Sleep -Milliseconds 55
                    }
                    $root=RxRect $h
                    $key="$count-$width-$icon-$mode-$active-$state"
                    $file=Join-Path $images "$key.png"
                    RxCapture $h $file
                    $bmp=[Drawing.Bitmap]::new($file)
                    try {
                        $dpi=[RxMatrix]::GetDpiForWindow($h)
                        $leftTint=FocusTint $leftChrome $root $bmp $dpi
                        $rightTint=FocusTint $rightChrome $root $bmp $dpi
                        $focusOk=if($active -eq 'left'){$leftTint -gt $rightTint+15}else{$rightTint -gt $leftTint+15}
                        $ls=ProbeLines $l $root $p.Id $bmp
                        $rs=ProbeLines $r $root $p.Id $bmp
                        $ms=ProbeLines $rail $root $p.Id $bmp
                        $splitLines=@(foreach($gripWindow in $split,$splitRight){
                            $grip=RxRect $gripWindow
                            [RxLines]::Scan($bmp,$grip.L-$root.L+1,$grip.T-$root.T+10,
                                $grip.R-$root.L-1,$grip.B-$root.T-10,12)
                        })
                    }finally{$bmp.Dispose()}
                    $lines=@($ls.Lines+$rs.Lines+$ms.Lines+$splitLines)
                    $ok=$focusOk -and $ms.Client -eq $ms.Column -and $ms.Rows -eq $count -and $lines.Count -eq 0
                    if(!$ok){"FAIL $key leftTint=$leftTint rightTint=$rightTint client=$($ms.Client) column=$($ms.Column) lines=$($lines -join ';')"}
                    $trace.Add([pscustomobject]@{
                        Items=$count;WidthDip=$width;IconDip=$icon;Window=$mode;WindowWidth=$root.R-$root.L
                        Active=$active;FocusVerified=$focusOk;Interaction=$state;Dpi=$dpi;RailScroll=$ms.Scroll
                        RailClient=$ms.Client;RailColumn=$ms.Column;RailBlankHeight=$ms.Empty
                        LeftLines=$ls.Lines.Count;RightLines=$rs.Lines.Count;RailLines=$ms.Lines.Count;DividerLines=$splitLines.Count
                        UnexpectedSegments=$lines -join ';';Passed=$ok;Screenshot="$key.png"
                    })
                }
            }
        }
        "Completed rail items=$count, width=$width, icon=$icon ($($trace.Count) screenshots)"
    }finally{
        if(!$p.HasExited){$null=$p.CloseMainWindow();$null=$p.WaitForExit(5000)}
    }
}}}
}finally{
    $trace | Export-Csv -LiteralPath (Join-Path $OutputDirectory 'matrix.csv') -NoTypeInformation
    $null=[RxLines]::SetThreadDpiAwarenessContext($dpiContext)
}
$bad=@($trace | Where-Object {!$_.Passed})
$scroll=@($trace | Where-Object {$_.Items -eq 20 -and $_.RailScroll}).Count
"Cases=$($trace.Count) passed=$($trace.Count-$bad.Count) failed=$($bad.Count) 20-row-scroll=$scroll" |
    Tee-Object -FilePath (Join-Path $OutputDirectory 'summary.txt')
if($bad.Count -or !$scroll){throw 'Visual regression detected or no 20-row scrollbar case was tested'}
if(!$Smoke -and $trace.Count -ne 324){throw 'Incomplete combination matrix'}

$cols=9;$tileW=232;$tileH=140
$rows=[int][Math]::Ceiling($trace.Count/$cols)
$sheet=[Drawing.Bitmap]::new($cols*$tileW,$rows*$tileH)
$g=[Drawing.Graphics]::FromImage($sheet)
$font=[Drawing.Font]::new('Consolas',8)
try{
    $g.Clear([Drawing.Color]::FromArgb(26,26,26))
    for($i=0;$i -lt $trace.Count;$i++){
        $record=$trace[$i]
        $x=($i%$cols)*$tileW;$y=[int][Math]::Floor($i/$cols)*$tileH
        $bmp=[Drawing.Bitmap]::new((Join-Path $images $record.Screenshot))
        try{
            $scale=[math]::Min(($tileW-8)/$bmp.Width,($tileH-22)/$bmp.Height)
            $g.DrawImage($bmp,$x+3,$y+15,[int]($bmp.Width*$scale),[int]($bmp.Height*$scale))
        }finally{$bmp.Dispose()}
        $caption=$record.Screenshot.Replace('.png','')
        $g.DrawString($caption,$font,[Drawing.Brushes]::WhiteSmoke,$x+2,$y+1)
    }
    $sheet.Save((Join-Path $OutputDirectory 'matrix-montage.png'),[Drawing.Imaging.ImageFormat]::Png)
}finally{$font.Dispose();$g.Dispose();$sheet.Dispose()}
