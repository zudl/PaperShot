; The installer for Windows, by client/scripts/package.sh: it gives the names below.
; For the current user and without administrator rights: the application replaces itself there.
#define Text StringChange(Name, "{", "{{")
#define Code StringChange(Name, "'", "''")

[Setup]
; Never another one: by it the next installer finds this installation.
AppId={#Id}
AppName={#Text}
AppVersion={#Version}
AppPublisher={#Text}
VersionInfoVersion={#Numbers}
VersionInfoProductTextVersion={#Version}
; Two editions can have one name. An installed one keeps its folder.
DefaultDirName={userpf}\{#Id}
PrivilegesRequired=lowest
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableWelcomePage=yes
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
ShowLanguageDialog=no
; Windows would end it after a while with work open; see `Quit`.
CloseApplications=no
SetupMutex={#Id}.Setup
SetupIconFile={#Icon}
; By default with the version, which an update of the application does not correct.
UninstallDisplayName={#Text}
UninstallDisplayIcon={app}\{#Text}.exe
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes

[Languages]
Name: en; MessagesFile: compiler:Default.isl
Name: ru; MessagesFile: compiler:Languages\Russian.isl

[Messages]
en.FinishedHeadingLabel=[name] is running
en.FinishedLabel=Its icon is next to the clock, maybe behind the ^ arrow.%n%nCtrl+Alt+5 takes a picture of an area.
en.ClickFinish=
en.ConfirmUninstall=Remove %1?%n%nYour captures, settings and sign-in stay on this computer.
ru.FinishedHeadingLabel=[name] работает
ru.FinishedLabel=Значок рядом с часами, возможно, за стрелкой ^.%n%nCtrl+Alt+5 — снимок области экрана.
ru.ClickFinish=
ru.ConfirmUninstall=Удалить %1?%n%nСнимки, настройки и вход в учётную запись останутся на этом компьютере.

[CustomMessages]
en.Busy=%1 is still open or has not finished: a recording, an upload or a question of its own.%n%nFinish there or quit it from its icon next to the clock, then press Retry.
ru.Busy=%1 ещё открыт или не закончил работу: запись, отправку или свой вопрос.%n%nЗавершите её или закройте программу через значок рядом с часами, затем нажмите «Повторить».
en.Unchanged=Nothing was changed. Start this installer again when %1 has finished.
ru.Unchanged=Ничего не изменено. Запустите установку ещё раз, когда %1 закончит работу.

[Files]
Source: "{#Program}"; DestDir: "{app}"; DestName: "{#Text}.exe"; Flags: replacesameversion
Source: "{#Texts}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#Text}"; Filename: "{app}\{#Text}.exe"

[Run]
Filename: "{app}\{#Text}.exe"; Flags: nowait

[Code]
const
  Instance = 'Local\{#Folder}.Instance';
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  WM_QUERYENDSESSION = $0011;
  WM_QUIT = $0012;
  WM_ENDSESSION = $0016;

function FindWindowEx(Parent, After: HWND; ClassName: String; Title: Cardinal): HWND;
  external 'FindWindowExW@user32.dll stdcall';
function GetWindowThreadProcessId(Window: HWND; var Process: DWORD): DWORD;
  external 'GetWindowThreadProcessId@user32.dll stdcall';
function SendMessageTimeout(Window: HWND; Message: UINT; W, L: Longint; Flags, Millis: UINT; var Answer: DWORD): Longint;
  external 'SendMessageTimeoutW@user32.dll stdcall';
function PostThreadMessage(Thread: DWORD; Message: UINT; W, L: Longint): BOOL;
  external 'PostThreadMessageW@user32.dll stdcall';
function OpenProcess(Access: DWORD; Inherit: BOOL; Process: DWORD): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function QueryFullProcessImageName(Process: THandle; Flags: DWORD; Path: String; var Size: DWORD): BOOL;
  external 'QueryFullProcessImageNameW@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';

function PathOf(Window: HWND): String;
var
  Id, Size: DWORD;
  Process: THandle;
begin
  Result := '';
  GetWindowThreadProcessId(Window, Id);
  Process := OpenProcess($1000, False, Id);
  if Process = 0 then
    Exit;
  Size := 1024;
  Result := StringOfChar(' ', Size);
  if QueryFullProcessImageName(Process, 0, Result, Size) then
    SetLength(Result, Size)
  else
    Result := '';
  CloseHandle(Process);
end;

{ Builds of other brands have such a window too. }
function Tray: HWND;
var
  Window: HWND;
  Count: Integer;
begin
  Result := 0;
  Count := 0;
  Window := FindWindowEx(0, 0, 'Shot.Tray', 0);
  while Window <> 0 do
  begin
    if CompareText(ExtractFileName(PathOf(Window)), '{#Code}.exe') = 0 then
    begin
      Result := Window;
      Exit;
    end;
    Count := Count + 1;
    Result := Window;
    Window := FindWindowEx(0, Window, 'Shot.Tray', 0);
  end;
  if Count <> 1 then
    Result := 0;
end;

{ As at the end of a session: the application saves all and says whether it may end. }
function Quit: Boolean;
var
  Window: HWND;
  Process, May, Ignored: DWORD;
  Tries: Integer;
begin
  while CheckForMutexes(Instance) do
  begin
    Window := Tray;
    May := 0;
    if Window <> 0 then
    begin
      if SendMessageTimeout(Window, WM_QUERYENDSESSION, 0, 1, 0, 30000, May) = 0 then
        May := 0;
      SendMessageTimeout(Window, WM_ENDSESSION, 0, 1, 0, 5000, Ignored);
      if May <> 0 then
      begin
        PostThreadMessage(GetWindowThreadProcessId(Window, Process), WM_QUIT, 0, 0);
        Tries := 0;
        while CheckForMutexes(Instance) and (Tries < 100) do
        begin
          Sleep(100);
          Tries := Tries + 1;
        end;
      end;
    end;
    if CheckForMutexes(Instance) and
      (SuppressibleMsgBox(FmtMessage(CustomMessage('Busy'), ['{#Code}']), mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY) then
    begin
      Result := False;
      Exit;
    end;
  end;
  Result := True;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if Quit then
    Result := ''
  else
    Result := FmtMessage(CustomMessage('Unchanged'), ['{#Code}']);
end;

function Command: String;
begin
  Result := '"' + ExpandConstant('{app}\') + '{#Code}.exe"';
end;

procedure CurStepChanged(Step: TSetupStep);
begin
  { Switched on in a copy at another place: it goes on with this one. }
  if (Step = ssPostInstall) and RegValueExists(HKCU, RunKey, '{#Folder}') then
    RegWriteStringValue(HKCU, RunKey, '{#Folder}', Command);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
var
  Known: String;
begin
  if (Step = usAppMutexCheck) and not Quit then
    Abort;
  if (Step = usUninstall) and RegQueryStringValue(HKCU, RunKey, '{#Folder}', Known) and (CompareText(Known, Command) = 0) then
    RegDeleteValue(HKCU, RunKey, '{#Folder}');
end;
