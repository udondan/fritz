Register-ArgumentCompleter -Native -CommandName fritz -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)

    # The words before the cursor. Never evaluated, so that redirections and
    # subexpressions in the line do not run.
    $words = @(foreach ($element in $commandAst.CommandElements) {
        $extent = $element.Extent
        if ($extent.StartOffset -ge $cursorPosition) { break }
        if ($extent.EndOffset -gt $cursorPosition) {
            $extent.Text.Substring(0, $cursorPosition - $extent.StartOffset)
        } elseif ($element -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
            $element.Value
        } else {
            $extent.Text
        }
    })
    if ($wordToComplete -eq "") {
        # Before PowerShell 7.3, an empty argument is dropped unless quoted.
        $passing = Get-Variable PSNativeCommandArgumentPassing -ValueOnly -ErrorAction Ignore
        $words += if ("$passing" -in "", "Legacy") { '""' } else { "" }
    }

    $previous = $env:COMPLETE
    $env:COMPLETE = "powershell"
    try {
        $results = & fritz -- @words
    } finally {
        $env:COMPLETE = $previous
    }
    $results | ForEach-Object {
        $value, $help = $_.Split("`t", 2)
        if (-not $help) { $help = $value }
        [System.Management.Automation.CompletionResult]::new($value, $value, 'ParameterValue', $help)
    }
}
