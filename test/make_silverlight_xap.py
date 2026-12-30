"""Builds test/silverlight.xap from silverlight_app.cs.

Needs only an installed Silverlight and the C# compiler that ships with
Windows; no Silverlight SDK.
"""

import os
import subprocess
import tempfile
import zipfile
from pathlib import Path

here = Path(__file__).resolve().parent
windows = Path(os.environ["WINDIR"])
compiler = windows / "Microsoft.NET" / "Framework" / "v4.0.30319" / "csc.exe"
installed = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Silverlight"
silverlight = max(p.parent for p in installed.glob("*/mscorlib.dll"))

MANIFEST = """<Deployment xmlns="http://schemas.microsoft.com/client/2007/deployment"
    xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
    EntryPointAssembly="App" EntryPointType="App" RuntimeVersion="5.0.61118.0">
  <Deployment.Parts>
    <AssemblyPart x:Name="App" Source="App.dll" />
  </Deployment.Parts>
</Deployment>
"""

with tempfile.TemporaryDirectory() as work:
    dll = Path(work) / "App.dll"
    references = ["mscorlib.dll", "System.dll", "System.Core.dll", "System.Windows.dll"]
    subprocess.run(
        [str(compiler), "/nologo", "/noconfig", "/nostdlib+", "/target:library", f"/out:{dll}"]
        + [f"/reference:{silverlight / name}" for name in references]
        + [str(here / "silverlight_app.cs")],
        check=True,
    )
    with zipfile.ZipFile(here / "silverlight.xap", "w", zipfile.ZIP_DEFLATED) as xap:
        xap.writestr("AppManifest.xaml", MANIFEST)
        xap.write(dll, "App.dll")
