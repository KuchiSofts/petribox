# Petribox: installs the programs every Windows sandbox has. Windows setup
# runs this as SYSTEM in its specialize pass, before the user exists, so
# the defaults imported here are the ones the new user gets.
#
# Everything here is optional: a failure is written to apps-notes.txt,
# which the first sign-in reports, and setup goes on.

param(
    [Parameter(Mandatory = $true)][string]$Stick
)

$home_dir = 'C:\ProgramData\Petribox'
New-Item -ItemType Directory -Force $home_dir | Out-Null
$notes = "$home_dir\apps-notes.txt"

function Note([string]$line) {
    Add-Content -Path $notes -Value $line
}

# The host's own note, when it left a program out.
foreach ($line in Get-Content "$Stick\apps-notes.txt" -ErrorAction SilentlyContinue) {
    Note $line
}

if (Test-Path "$Stick\vlc-setup.exe") {
    try {
        # No daily update check and no online subtitles: a sandbox sends
        # nothing on its own. Waiting with Start-Process would also wait for
        # any program setup starts (the player itself), so only setup is
        # waited for, for at most 10 minutes.
        $log = "$home_dir\vlc-setup.log"
        $vlc = Start-Process -FilePath "$Stick\vlc-setup.exe" -PassThru -ArgumentList `
            '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/ALLUSERS', '/NOUPDATECHECK', '/NOONLINESUBS', `
            "/LOG=`"$log`""
        # Read now: PowerShell gives no exit code for a process whose
        # handle it never opened.
        $null = $vlc.Handle
        $finished = $vlc.WaitForExit(600000)
        # Nothing setup opened may run on into the image.
        Get-Process -Name 'vlc*' -ErrorAction SilentlyContinue | Stop-Process -Force
        if (-not $finished) {
            Stop-Process -Id $vlc.Id -Force -ErrorAction SilentlyContinue
            $last = Get-Content $log -Tail 1 -ErrorAction SilentlyContinue
            Note "VLC Redesign setup took over 10 minutes and was stopped: $last"
        } elseif ($vlc.ExitCode -ne 0) {
            Note "VLC Redesign setup ended with $($vlc.ExitCode)"
        } else {
            # A new user starts with the defaults imported here.
            $types = '.mp4', '.mkv', '.avi', '.mov', '.wmv', '.webm', '.flv', '.m4v', '.mpg', '.mpeg',
                '.ts', '.m2ts', '.3gp', '.ogv', '.mp3', '.m4a', '.aac', '.flac', '.wav', '.ogg', '.opus',
                '.wma', '.m3u', '.m3u8'
            $lines = foreach ($ext in $types) {
                "  <Association Identifier=`"$ext`" ProgId=`"VLCRedesign$ext`" ApplicationName=`"VLC Redesign`" />"
            }
            $xml = "<?xml version=`"1.0`" encoding=`"UTF-8`"?>`r`n<DefaultAssociations>`r`n" +
                ($lines -join "`r`n") + "`r`n</DefaultAssociations>`r`n"
            $file = "$home_dir\default-apps.xml"
            Set-Content -Path $file -Value $xml -Encoding UTF8
            & dism.exe /Online "/Import-DefaultAppAssociations:$file" /Quiet | Out-Null
            if ($LASTEXITCODE -ne 0) {
                Note "VLC Redesign is installed but not the default player: DISM ended with $LASTEXITCODE"
            }
        }
    } catch {
        Note "VLC Redesign was not installed: $($_.Exception.Message)"
    }
}
