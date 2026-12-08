# Last application crash events (Windows Error Reporting, event 1000) for Rust Commander.
Get-WinEvent -FilterHashtable @{LogName='Application'; Id=1000} -MaxEvents 5 |
  Where-Object { $_.Message -like '*RustCommander*' } | Select-Object -First 2 |
  ForEach-Object { $_.TimeCreated.ToString(); ($_.Message -replace '\s+', ' ') }
