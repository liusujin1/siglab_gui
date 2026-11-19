function Get-NativePeInfo {
    param([Parameter(Mandatory=$true)][string]$Path)
    $bytes = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($bytes, 0x3c)
    if ([BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550) { throw "Invalid PE file: $Path" }
    $optional = $pe + 24
    if ([BitConverter]::ToUInt16($bytes, $optional) -ne 0x20b) { throw "Expected PE32+ file: $Path" }
    $sectionCount = [BitConverter]::ToUInt16($bytes, $pe+6)
    $sectionStart = $optional + [BitConverter]::ToUInt16($bytes, $pe+20)
    $sections = @(for ($i=0; $i -lt $sectionCount; $i++) {
        $section = $sectionStart + $i*40
        [pscustomobject]@{
            Start=[BitConverter]::ToUInt32($bytes,$section+12)
            Size=[Math]::Max([BitConverter]::ToUInt32($bytes,$section+8),[BitConverter]::ToUInt32($bytes,$section+16))
            Raw=[BitConverter]::ToUInt32($bytes,$section+20)
        }
    })
    function Convert-Rva([uint32]$Rva) {
        foreach ($section in $sections) {
            if ($Rva -ge $section.Start -and $Rva -lt ($section.Start+$section.Size)) {
                return [int]($section.Raw+$Rva-$section.Start)
            }
        }
        throw "Invalid PE RVA in $Path"
    }
    $imports = @()
    $directoryRva = [BitConverter]::ToUInt32($bytes,$optional+120)
    if ($directoryRva -ne 0) {
        $descriptor = Convert-Rva $directoryRva
        while ([BitConverter]::ToUInt32($bytes,$descriptor+12) -ne 0) {
            $name = Convert-Rva ([BitConverter]::ToUInt32($bytes,$descriptor+12))
            $end = $name
            while ($bytes[$end] -ne 0) { $end++ }
            $imports += [Text.Encoding]::ASCII.GetString($bytes,$name,$end-$name).ToLowerInvariant()
            $descriptor += 20
        }
    }
    [pscustomobject]@{
        File=[IO.Path]::GetFileName($Path)
        Machine=[BitConverter]::ToUInt16($bytes,$pe+4)
        OsMajor=[BitConverter]::ToUInt16($bytes,$optional+40)
        OsMinor=[BitConverter]::ToUInt16($bytes,$optional+42)
        SubsystemMajor=[BitConverter]::ToUInt16($bytes,$optional+48)
        SubsystemMinor=[BitConverter]::ToUInt16($bytes,$optional+50)
        Imports=$imports
    }
}
