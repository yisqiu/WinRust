
param([string]$Exe='C:\Program Files\rust-explorer\rust-explorer.exe',[int]$Width=44,[string]$Prefix='G25',[switch]$Probe,[int]$ExtraItems=0,[ValidateSet(16,32)][int]$Icon=16,[switch]$Library,[string]$OutputDirectory=$PSScriptRoot)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies @([Drawing.Bitmap].Assembly.Location,[Drawing.Point].Assembly.Location,(Join-Path $PSHOME "ref/System.Collections.dll"),(Join-Path $PSHOME "ref/System.Runtime.dll")) @"
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Text;
public static class RxLines {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int L,T,R,B; }
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X,Y; }
    [DllImport("user32")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32")] public static extern bool GetWindowRect(IntPtr h,out Rect rect);
    [DllImport("user32")] public static extern bool GetClientRect(IntPtr h,out Rect rect);
    [DllImport("user32")] public static extern bool ScreenToClient(IntPtr h,ref Point point);
    [DllImport("user32")] public static extern bool ClientToScreen(IntPtr h,ref Point point);
    [DllImport("user32")] public static extern IntPtr ChildWindowFromPointEx(IntPtr h,Point point,uint flags);
    [DllImport("user32")] public static extern bool PrintWindow(IntPtr h,IntPtr dc,uint flags);
    [DllImport("user32",CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr h,IntPtr prev,string cls,IntPtr title);
    [DllImport("user32",CharSet=CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr h,uint msg,IntPtr wp,IntPtr lp);
    [DllImport("user32",CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h,StringBuilder cls,int count);
    public static string Class(IntPtr h) { var b=new StringBuilder(128); GetClassName(h,b,b.Capacity);return b.ToString(); }
    public static IntPtr Owner(IntPtr root,int x,int y) {
        var h=root;
        for(int depth=0;depth<8;depth++) {
            var p=new Point { X=x,Y=y };
            if(!ScreenToClient(h,ref p))break;
            var child=ChildWindowFromPointEx(h,p,1|2|4);
            if(child==IntPtr.Zero || child==h)break;
            h=child;
        }
        return h;
    }
    public static string[] Scan(Bitmap bmp,int x0,int y0,int x1,int y1,int minimum) {
                var lines=new List<string>();
        var data=bmp.LockBits(new Rectangle(0,0,bmp.Width,bmp.Height), ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        int pitch=data.Stride/4;
        if(pitch<=0){bmp.UnlockBits(data);throw new InvalidOperationException("Unexpected bitmap stride");}
        var pixels=new int[pitch*bmp.Height];
        try {Marshal.Copy(data.Scan0,pixels,0,pixels.Length);} finally {bmp.UnlockBits(data);}
        for(int mode=0;mode<2;mode++) {
            int low=mode==0?x0:y0, high=mode==0?x1:y1;
            int start=mode==0?y0:x0, end=mode==0?y1:x1;
            for(int cross=low;cross<high;cross++) {
                int run=start; int px=0; bool previous=false;
                for(int pos=start;pos<=end;pos++) {
                    int x=mode==0?cross:pos,y=mode==0?pos:cross;
                    int c=0; bool line=false;
                    if(pos<end) {
                        c=pixels[y*pitch+x];
                        int a=pixels[(y-(mode==0?0:1))*pitch+x-(mode==0?1:0)];
                        int b=pixels[(y+(mode==0?0:1))*pitch+x+(mode==0?1:0)];
                        line=(c!=a && c!=b) || (c!=a && mode==0 && cross==high-1);
                    }
                    if(!(line && previous && c==px)) {
                        if(previous && pos-run>=minimum) lines.Add((mode==0?"V":"H")+","+cross+","+run+","+pos+","+px.ToString("X8"));
                        run=pos;
                    }
                    px=c; previous=line;
                }
            }
        }
        return lines.ToArray();
    }
}
"@
function RxRect([IntPtr]$h,[switch]$Client){
    $r=[RxLines+Rect]::new()
    $ok=if($Client){[RxLines]::GetClientRect($h,[ref]$r)}else{[RxLines]::GetWindowRect($h,[ref]$r)}
    if(!$ok){throw "Could not query window $h"}
    $r
}
function RxCapture([IntPtr]$h,[string]$path) {
    $w=RxRect $h
    $bitmap=[Drawing.Bitmap]::new($w.R-$w.L,$w.B-$w.T)
    $g=[Drawing.Graphics]::FromImage($bitmap)
    try {
        $dc=$g.GetHdc()
        try {if(![RxLines]::PrintWindow($h,$dc,2)){throw 'PrintWindow failed'}}finally{$g.ReleaseHdc($dc)}
        $bitmap.Save($path,[Drawing.Imaging.ImageFormat]::Png)
    }finally{$g.Dispose();$bitmap.Dispose()}
}
if($Library){return}
$dpi=[RxLines]::SetThreadDpiAwarenessContext(-4)
$q=$OutputDirectory
$null=New-Item -ItemType Directory -Path $q -Force
$profile=Join-Path $env:TEMP "WinRust-lines-$PID"
$config=Join-Path $profile 'rust-explorer'
$left=Join-Path $profile 'Left'
$right=Join-Path $profile 'Right'
$null=New-Item -ItemType Directory -Path $config,$left,$right
foreach($path in $left,$right){[IO.File]::WriteAllText((Join-Path $path 'one.txt'),'1')}
@('[settings]',('"rail-width.txt" = "{0}"' -f $Width),('"rail-icon.txt" = "{0}"' -f $Icon)) | Set-Content -LiteralPath (Join-Path $config 'workspace.toml')
if($ExtraItems -gt 0){
    $entries=1..$ExtraItems | ForEach-Object { @($_,0,0,"QA 目录 $_",$left) -join [char]9 }
    [IO.File]::WriteAllLines((Join-Path $config 'workspace-shortcuts.tsv'),[string[]]$entries)
}
$info=[Diagnostics.ProcessStartInfo]::new($Exe)
$info.UseShellExecute=$false
$info.Environment['APPDATA']=$profile
foreach($arg in $left,'--right',$right){$info.ArgumentList.Add($arg)}
$p=[Diagnostics.Process]::Start($info)
try {
    for($i=0;$i -lt 100;$i++){
        $p.Refresh();$h=$p.MainWindowHandle
        if($h -ne [IntPtr]::Zero){break}
        Start-Sleep -Milliseconds 50
    }
    if($h -eq [IntPtr]::Zero){throw 'Fixture window did not appear'}
    $handle=[IntPtr]::Zero
    $lists=for($i=0;$i -lt 3;$i++){
        $handle=[RxLines]::FindWindowEx($h,$handle,'SysListView32',[IntPtr]::Zero)
        if($handle -eq [IntPtr]::Zero){throw 'Fixture list did not appear'}
        $handle
    }
    $rail=$lists[2]
    Start-Sleep -Milliseconds 500
    $root=RxRect $h
    $views=@('left list','right list','middle rail')
    $report=[Collections.Generic.List[object]]::new()
    $cases=@('original')
    if($Probe){$cases+=@('narrow-column','wide-column')}
    foreach($case in $cases){
        $screen=RxRect $rail
        $cw=(RxRect $rail -Client).R
        if($case -eq 'narrow-column'){$null=[RxLines]::SendMessage($rail,0x101E,0,[IntPtr]($cw-8))}
        if($case -eq 'wide-column'){$null=[RxLines]::SendMessage($rail,0x101E,0,[IntPtr]($cw+12))}
        Start-Sleep -Milliseconds 180
        $image=Join-Path $q "$Prefix-$case.png"
        RxCapture $h $image
        $bmp=[Drawing.Bitmap]::new($image)
        try {
            for($i=0;$i -lt $lists.Count;$i++){
                $list=$lists[$i]
                $screen=RxRect $list
                $client=RxRect $list -Client
                $col=[RxLines]::SendMessage($list,0x101D,0,0).ToInt64()
                $n=[RxLines]::SendMessage($list,0x1004,0,0).ToInt64()
                $point=[RxLines+Point]::new()
                $null=[RxLines]::ClientToScreen($list,[ref]$point)
                $x=$point.X-$root.L;$y=$point.Y-$root.T
                $top=$y + [int]($client.B*0.60)
                $hits=[RxLines]::Scan($bmp,$x,$top,$x+$client.R,$y+$client.B-2,35)
                if(!$hits.Count){$hits=@('none')}
                foreach($hit in $hits) {
                    $owner=$list
                    $axis,$at,$from,$to,$rgb=$hit.Split(',')
                    if($axis -eq 'V'){$owner=[RxLines]::Owner($h,$root.L+[int]$at,$root.T+[int](([int]$from+[int]$to)/2))}
                    if($axis -eq 'H'){$owner=[RxLines]::Owner($h,$root.L+[int](([int]$from+[int]$to)/2),$root.T+[int]$at)}
                    $report.Add([pscustomobject]@{Case=$case;Role=$views[$i];Owner=$owner.ToInt64();Class=[RxLines]::Class($owner);Rows=$n;Client=$client.R;Col0=$col;ClientX=$x;Line=$hit})
                }
            }
        }finally{$bmp.Dispose()}
    }
    $report | Export-Csv -LiteralPath (Join-Path $q "$Prefix-lines.csv") -NoTypeInformation
    $report | Format-Table -AutoSize
}finally{
    if(!$p.HasExited){$null=$p.CloseMainWindow();$null=$p.WaitForExit(5000)}
    $null=[RxLines]::SetThreadDpiAwarenessContext($dpi)
}
