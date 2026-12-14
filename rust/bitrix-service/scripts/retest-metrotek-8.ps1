param(
    [Parameter(Mandatory=$true)][string]$MergedPath,
    [switch]$Apply
)
$ErrorActionPreference = 'Stop'
# Explicit, test-only correction of existing item 8. No creates, no DB edits.
$expectedGuid = '01a1eda2-93e1-7de7-a4c0-e6ef4312f232'
$expectedSha = '8f521d9cc71a3b3c891bcf1775b9df70035c4369ed5edf687ecba7f204b91c74'
$merged = Get-Content -LiteralPath $MergedPath -Raw -Encoding UTF8 | ConvertFrom-Json
if ($merged.document_type -ne 'contract' -or $merged.own_number -ne '171126' -or $merged.own_date -ne '2026-11-17' -or $merged.our_inn -ne '3000011640' -or $merged.counterparty_inn -ne '6234205212' -or -not ($merged.PSObject.Properties.Name -contains 'amount_rub') -or $null -ne $merged.amount_rub) { throw 'Retest did not confirm the expected identity and null amount.' }
$lines = @(Get-Content -LiteralPath '.env' | Where-Object { $_ -match '^\s*BITRIX_WEBHOOK\s*=' })
if ($lines.Count -ne 1) { throw 'Expected exactly one BITRIX_WEBHOOK in .env.' }
$hook = ($lines[0] -split '=', 2)[1].Trim().Trim("'").Trim('"').TrimEnd('/')
if ($hook -notmatch '^https://relits\.bitrix24\.ru/rest/[0-9]+/[^/]+$') { throw 'Unexpected portal webhook.' }
function Call-Bitrix($method, $payload) {
    $body = ConvertTo-Json -InputObject $payload -Depth 30 -Compress
    try { $r = Invoke-RestMethod -Method Post -Uri "$hook/$method.json" -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body)) }
    catch { throw "REST call failed: $method. Inspect the portal before retrying." }
    if ($r.error) { throw "REST API rejected $method." }
    return $r.result
}
$meta = (Call-Bitrix 'crm.item.fields' @{entityTypeId=1140}).fields
function Wire-Name($key) {
    $prop = $meta.PSObject.Properties[$key]
    if (-not $prop -or $prop.Value.upperName -notmatch '^UF_CRM_52_[A-Z0-9_]+$') { throw "Missing REST name for $key" }
    return [string]$prop.Value.upperName
}
$amountKey = Wire-Name 'ufCrm52Contractamount'
$sourceKey = Wire-Name 'ufCrm52SourceText'
$guidKey = Wire-Name 'ufCrm52IdSaby'
$numberKey = Wire-Name 'ufCrm52ContractNumber'
$dateKey = Wire-Name 'ufCrm52DocDate'
$ourKey = Wire-Name 'ufCrm52PartyAInn'
$otherKey = Wire-Name 'ufCrm52PartyBInn'
function Read-Card { (Call-Bitrix 'crm.item.get' @{entityTypeId=1140;id=8;useOriginalUfNames='Y'}).item }
$item = Read-Card
if ($item.id -ne 8 -or $item.categoryId -ne 74 -or $item.stageId -ne 'DT1140_74:NEW' -or $item.$guidKey -ne $expectedGuid -or $item.$numberKey -ne '171126' -or ([string]$item.$dateKey) -notmatch '^2026-11-17(?:T|$)' -or $item.$ourKey -ne '3000011640' -or $item.$otherKey -ne '6234205212') { throw 'Card identity/stage mismatch; no write.' }
$source = $item.$sourceKey | ConvertFrom-Json
if ($source.source_sha256 -ne $expectedSha -or $source.recognition.own_number -ne '171126' -or $source.recognition.document_type -ne 'contract' -or $source.recognition.our_inn -ne '3000011640' -or $source.recognition.counterparty_inn -ne '6234205212' -or -not ($source.recognition.PSObject.Properties.Name -contains 'amount_rub')) { throw 'Stored original/recognition mismatch; no write.' }
if ([string]::IsNullOrWhiteSpace([string]$item.$amountKey) -and $null -eq $source.recognition.amount_rub) { Write-Output '[RETEST CARD] PASS; id=8 amount already empty'; return }
if (([string]$item.$amountKey) -notmatch '^225150(?:[.,]0{1,2})?(?:\|RUB)?$' -or ([string]$source.recognition.amount_rub) -notmatch '^225150(?:[.,]0{1,2})?$') { throw 'Unexpected current amount; no write. Review manually.' }
Write-Output "[RETEST CARD] id=8 current_amount=$($item.$amountKey) expected=EMPTY"
if (-not $Apply) { Write-Output '[RETEST CARD] Preview only. Use -Apply after checking the AI retest.'; return }
# Save just the two old values; do not capture credentials or machine file URLs.
$backup = Join-Path (Get-Location) ("metrotek-card8-before-" + [Guid]::NewGuid().ToString('N') + '.json')
@{entityTypeId=1140;id=8;amount=$item.$amountKey;source_text=$item.$sourceKey} | ConvertTo-Json -Depth 10 | Out-File -LiteralPath $backup -Encoding utf8 -NoClobber
$source.recognition.amount_rub = $null
$fields = @{}
$fields[$amountKey] = ''
$fields[$sourceKey] = ConvertTo-Json -InputObject $source -Depth 30 -Compress
$null = Call-Bitrix 'crm.item.update' @{entityTypeId=1140;id=8;useOriginalUfNames='Y';fields=$fields}
$after = Read-Card
$afterSource = $after.$sourceKey | ConvertFrom-Json
if ($after.id -ne 8 -or $after.$guidKey -ne $expectedGuid -or -not [string]::IsNullOrWhiteSpace([string]$after.$amountKey) -or $afterSource.source_sha256 -ne $expectedSha -or $null -ne $afterSource.recognition.amount_rub) { throw 'Read-back failed. No automatic retry; inspect item 8 and backup.' }
Write-Output "[RETEST CARD] PASS id=8 amount=EMPTY; backup=$backup"
