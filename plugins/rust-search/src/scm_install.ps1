$ErrorActionPreference='Stop'
$program=[Environment]::GetFolderPath('ProgramFiles')
if([string]::IsNullOrEmpty($program) -or
    ![IO.Path]::GetFullPath($dir).Equals((Join-Path $program $prefix),[StringComparison]::OrdinalIgnoreCase)){
    throw 'Index service directory must be under system Program Files'
}
$exe=Join-Path $dir 'rs.exe'
function ServiceImage($name) {
    $p="HKLM:\SYSTEM\CurrentControlSet\Services\$name"
    if(Test-Path -LiteralPath $p){ (Get-ItemProperty -LiteralPath $p).ImagePath }
}
function OwnedImage($name,$image) {
    return $image -and $image.StartsWith(('"' + $exe + '" -d ' + $name.Substring($name.Length-1) + ' --service --allow '),[StringComparison]::OrdinalIgnoreCase)
}
function CallSc([string[]]$a) {
    $o=& "$env:SystemRoot\System32\sc.exe" @a
    if($LASTEXITCODE){throw ($o -join ' ')}
}
function StopIndex($name) {
    if($svc=Get-Service -Name $name -ErrorAction SilentlyContinue){
        if($svc.Status -ne 'Stopped'){ Stop-Service -Name $name; $svc.WaitForStatus('Stopped',[TimeSpan]::FromSeconds(45)) }
    }
}
function DeleteIndex($name) {
    $image=ServiceImage $name
    if(!$image){return}
    if(!(OwnedImage $name $image)){throw "Unowned service: $name"}
    StopIndex $name
    CallSc @('delete',$name)
    $watch=[Diagnostics.Stopwatch]::StartNew()
    while((Test-Path -LiteralPath "HKLM:\SYSTEM\CurrentControlSet\Services\$name") -and $watch.Elapsed.TotalSeconds -lt 5){
        Start-Sleep -Milliseconds 50
    }
    if(Test-Path -LiteralPath "HKLM:\SYSTEM\CurrentControlSet\Services\$name"){throw "Close Services console and retry: $name"}
}
function AddIndex($name,$image) {
    $d=$name.Substring($name.Length-1)
    New-Service -Name $name -DisplayName ('WinRust Search ({0}:) [{1}]' -f $d,$prefix) -BinaryPathName $image -StartupType Automatic | Out-Null
    CallSc @('config',$name,'start=','delayed-auto')
    CallSc @('failure',$name,'reset=','86400','actions=','restart/1000/restart/3000/restart/10000')
    CallSc @('failureflag',$name,'1')
}
$possible=65..90 | ForEach-Object {"$prefix-$([char]$_)"}
$existing=@($possible | ForEach-Object {
    if($image=ServiceImage $_){
        if(!(OwnedImage $_ $image)){throw "Unowned service: $_"}
        [pscustomobject]@{Name=$_;Image=$image;Running=((Get-Service -Name $_).Status -eq 'Running')}
    }
})
$legacy=@(Get-ScheduledTask -TaskPath '\' -ErrorAction SilentlyContinue |
    Where-Object { $_.TaskName -eq $prefix -or $_.TaskName -in $possible })
if($action -eq 'uninstall'){
    foreach($row in $existing){DeleteIndex $row.Name}
    foreach($t in $legacy){
        if($t.State -eq 'Running'){Stop-ScheduledTask -InputObject $t}
        Unregister-ScheduledTask -InputObject $t -Confirm:$false
    }
    return
}

$tasks=@($legacy | ForEach-Object {
    [pscustomobject]@{Name=$_.TaskName; Xml=(Export-ScheduledTask -TaskName $_.TaskName -TaskPath '\'); Running=($_.State -eq 'Running')}
})
$names=@($drives.Split(',') | ForEach-Object {"$prefix-$_"})
$created=[Collections.Generic.List[string]]::new()
$deleted=[Collections.Generic.List[string]]::new()
$kept=[Collections.Generic.List[string]]::new()
$backup=Join-Path $dir ('rs.exe.backup-'+$PID)
$new=Join-Path $dir ('rs.exe.incoming-'+$PID)
$replaced=$false
New-Item -ItemType Directory -Path $dir -Force | Out-Null
if(![IO.Path]::GetFullPath($source).Equals($exe,[StringComparison]::OrdinalIgnoreCase)){
    Copy-Item -LiteralPath $source -Destination $new
}
try {
    foreach($t in $legacy){if($t.State -eq 'Running'){ Stop-ScheduledTask -InputObject $t }}
    foreach($old in $existing){
        StopIndex $old.Name
        if($old.Name -notin $names -or (ServiceImage $old.Name) -notlike "* --allow $sid"){
            [void]$deleted.Add($old.Name)
            DeleteIndex $old.Name
        }else{ [void]$kept.Add($old.Name) }
    }
    if($legacy.Count -gt 0){Start-Sleep -Milliseconds 1000}
    if(Test-Path -LiteralPath $new){
        if(Test-Path -LiteralPath $exe){[IO.File]::Replace($new,$exe,$backup)}
        else{[IO.File]::Move($new,$exe)}
        $replaced=$true
    }
    foreach($name in $names){
        $d=$name.Substring($name.Length-1)
        if($name -notin $kept){
            $image='"'+$exe+'" -d '+$d+' --service --allow '+$sid
            [void]$created.Add($name)
            AddIndex $name $image
        }
        Start-Service -Name $name
        (Get-Service -Name $name).WaitForStatus('Running',[TimeSpan]::FromSeconds(90))
    }
    foreach($t in $legacy){Unregister-ScheduledTask -InputObject $t -Confirm:$false}
    if(Test-Path -LiteralPath $backup){Remove-Item -LiteralPath $backup -Force}
} catch {
    $problem=$_
    foreach($name in $created){try{DeleteIndex $name}catch{Write-Warning $_}}
    foreach($name in $kept){try{StopIndex $name}catch{Write-Warning $_}}
    if($replaced){
        if(Test-Path -LiteralPath $backup){[IO.File]::Replace($backup,$exe,[NullString]::Value)}
        else{Remove-Item -LiteralPath $exe -Force -ErrorAction SilentlyContinue}
    }
    foreach($old in $existing){
        try{
            if($old.Name -in $deleted -and !(ServiceImage $old.Name)){AddIndex $old.Name $old.Image}
            if($old.Running){Start-Service -Name $old.Name}
        }catch{Write-Warning $_}
    }
    foreach($t in $tasks){
        try{
            if(!(Get-ScheduledTask -TaskName $t.Name -TaskPath '\' -ErrorAction SilentlyContinue)){
                Register-ScheduledTask -TaskName $t.Name -TaskPath '\' -Xml $t.Xml | Out-Null
            }
            if($t.Running){Start-ScheduledTask -TaskName $t.Name -TaskPath '\'}
        }catch{Write-Warning $_}
    }
    throw $problem
} finally {
    if(Test-Path -LiteralPath $new){Remove-Item -LiteralPath $new -Force}
}
