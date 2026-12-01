# Point each coding agent's own folder names at the shared rules in .agents/ (see AGENTS.md,
# "Where the rules live"). Uses directory junctions, which Windows allows without Developer Mode
# or admin rights; on Linux and macOS it makes symbolic links. Safe to run again.
#   pwsh -NoProfile -File scripts/link-agent-rules.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$links = [ordered]@{
	'.claude/rules'  = '.agents/rules'   # Claude Code
	'.claude/skills' = '.agents/skills'  # Claude Code
	'.agent'         = '.agents'         # Gemini / Antigravity (agy, Neon)
	'.omp/rules'     = '.agents/rules'   # oh-my-pi
	'.omp/skills'    = '.agents/skills'  # oh-my-pi
}
foreach ($name in $links.Keys) {
	$link = Join-Path $root $name
	$target = Join-Path $root $links[$name]
	$item = Get-Item -LiteralPath $link -Force -ErrorAction SilentlyContinue
	if ($item) {
		if ($item.LinkType) { Remove-Item -LiteralPath $link -Force; }
		else { Write-Warning "$name is a real folder, not a link; left alone (move its files into $($links[$name]) first)"; continue }
	}
	New-Item -ItemType Directory -Force -Path (Split-Path -Parent $link) | Out-Null
	if ($IsWindows -or $env:OS -eq 'Windows_NT') { New-Item -ItemType Junction -Path $link -Target $target | Out-Null }
	else { New-Item -ItemType SymbolicLink -Path $link -Target $target | Out-Null }
	Write-Host "$name -> $($links[$name])"
}
