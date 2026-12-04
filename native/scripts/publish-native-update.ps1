function Publish-NativeUpdate(
    [string]$PublicManifestUrl, [string]$BaselineManifest, [string]$Manifest,
    [string]$Package, [string]$Verification
) {
    $endpoint = [uri]$PublicManifestUrl
    if ($endpoint.AbsoluteUri -cne 'https://vna.liusujin.de:8443/vna-rust/manifest.json') {
        throw 'This SSH publisher is configured only for the VNA Native public stable endpoint.'
    }
    $manifestHash = Get-Sha256 $Manifest
    $baselineHash = Get-Sha256 $BaselineManifest
    $live = Join-Path $Verification 'public-live-before.json'
    Invoke-WebRequest -UseBasicParsing -TimeoutSec 20 -Uri $endpoint -OutFile $live
    $liveHash = Get-Sha256 $live
    if ($liveHash -eq $manifestHash) { return }
    if ($liveHash -ne $baselineHash) { throw 'Public stable changed since release verification began.' }

    $gitSsh = Join-Path $env:ProgramFiles 'Git\usr\bin'
    $ssh = Join-Path $gitSsh 'ssh.exe'
    $scp = Join-Path $gitSsh 'scp.exe'
    $known = Join-Path $env:USERPROFILE '.ssh\known_hosts'
    $options = @('-o', "UserKnownHostsFile=$known", '-o', 'BatchMode=yes', '-o',
        'StrictHostKeyChecking=yes', '-o', 'ConnectTimeout=10')
    $remote = '/volume1/docker/pythonvna-update/www/vna-rust'
    $manifestData = Read-JsonFile $Manifest
    $name = Split-Path -Leaf $Package
    if ($name -notmatch '^VNA_Native_v\d+\.\d+\.\d+(?:\.\d+)?\.zip$' -or
        $manifestData.full.sha256 -ne (Get-Sha256 $Package)) { throw 'Invalid public release archive.' }
    $hash = $manifestData.full.sha256
    $suffix = [guid]::NewGuid().ToString('N')
    $packageStage = ".$name.$suffix.upload"
    $manifestStage = ".manifest.$suffix.upload"
    foreach ($upload in @(@{ source = $Package; target = $packageStage }, @{ source = $Manifest; target = $manifestStage })) {
        Push-Location -LiteralPath (Split-Path -Parent $upload.source)
        try {
            $leaf = Split-Path -Leaf $upload.source
            & $scp -q @options "./$leaf" "debian:$remote/$($upload.target)"
            if ($LASTEXITCODE) { throw "Public upload failed: $leaf" }
        } finally { Pop-Location }
    }
    function Invoke-ReleaseServer([string]$Command) {
        & $ssh @options debian $Command.Replace("`r", '')
        if ($LASTEXITCODE) { throw 'Public release server command failed.' }
    }

    Invoke-ReleaseServer @"
set -eu
cd $remote
printf '%s  %s\n' $baselineHash manifest.json | sha256sum -c -
printf '%s  %s\n' $hash $packageStage | sha256sum -c -
printf '%s  %s\n' $manifestHash $manifestStage | sha256sum -c -
chmod 644 $packageStage $manifestStage
ln $packageStage $name 2>/dev/null || test -f $name
printf '%s  %s\n' $hash $name | sha256sum -c -
unlink $packageStage
"@
    $downloaded = Join-Path $Verification 'public-check.zip'
    Invoke-WebRequest -UseBasicParsing -TimeoutSec 45 -Uri $manifestData.full.url -OutFile $downloaded
    if ((Get-Item -LiteralPath $downloaded).Length -ne $manifestData.full.size -or (Get-Sha256 $downloaded) -ne $hash) {
        throw 'The staged HTTPS package differs from the verified archive.'
    }
    Invoke-ReleaseServer @"
set -eu
cd $remote
exec 9>>.native-release.lock
flock -w 15 -x 9
printf '%s  %s\n' $baselineHash manifest.json | sha256sum -c -
printf '%s  %s\n' $manifestHash $manifestStage | sha256sum -c -
printf '%s  %s\n' $hash $name | sha256sum -c -
mv -T $manifestStage manifest.json
printf '%s  %s\n' $manifestHash manifest.json | sha256sum -c -
"@
}
