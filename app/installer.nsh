; The browser keeps mdm-host.exe running, so its file can't be replaced or
; removed. It is safe to end: the extension starts it again by itself.
!macro NSIS_HOOK_PREINSTALL
  nsExec::Exec 'taskkill /F /IM mdm-host.exe'
  Pop $0
  Sleep 500
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'taskkill /F /IM mdm-host.exe'
  Pop $0
  Sleep 500
!macroend
