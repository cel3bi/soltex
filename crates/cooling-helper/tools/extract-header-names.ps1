# Writes ..\data\header-names.txt: what each known motherboard calls its fan headers, as LibreHardwareMonitorLib 0.9.6 has it.
# The library is loaded, but only its lookup tables are called with empty stand-in chips: no driver, port or sensor is touched.
#   powershell -ExecutionPolicy Bypass -File extract-header-names.ps1 [-Library <LibreHardwareMonitorLib.dll>]
param(
    [string]$Library = "$env:USERPROFILE\.nuget\packages\librehardwaremonitorlib\0.9.6\runtimes\win-x64\lib\net472\LibreHardwareMonitorLib.dll",
    [string]$Output = (Join-Path $PSScriptRoot '..\data\header-names.txt')
)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Collections;
using System.Collections.Generic;
using System.Linq;
using System.Reflection;
using System.Runtime.Serialization;
using System.Text;

public static class HeaderNames
{
    const BindingFlags Any = BindingFlags.Static | BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic;
    const int Slots = 8;
    static readonly string[] Chips =
    {
        "NCT610XD", "NCT6771F", "NCT6776F", "NCT6779D", "NCT6791D", "NCT6792D", "NCT6792DA", "NCT6793D", "NCT6795D", "NCT6796D",
        "NCT6796DR", "NCT6796DS", "NCT6797D", "NCT6798D", "NCT6799D", "NCT6701D",
        "IT8613E", "IT8620E", "IT8628E", "IT8686E", "IT8688E", "IT8689E", "IT8721F", "IT8728F", "IT8771E", "IT8772E", "IT8790E",
        "IT8792E", "IT87952E"
    };

    public static string Write(string library)
    {
        Assembly lib = Assembly.LoadFile(library);
        string ns = "LibreHardwareMonitor.Hardware.Motherboard.";
        Type chipType = lib.GetType(ns + "Lpc.Chip"), makerType = lib.GetType(ns + "Manufacturer"), modelType = lib.GetType(ns + "Model");
        MethodInfo lookup = lib.GetType(ns + "SuperIOHardware").GetMethod("GetBoardSpecificConfiguration", Any);
        MethodInfo getModel = lib.GetType(ns + "Identification").GetMethod("GetModel", Any);

        // The board names are the string literals GetModel compares with; asking it says which model each one means.
        SortedDictionary<string, List<string>> boards = new SortedDictionary<string, List<string>>(StringComparer.Ordinal);
        byte[] code = getModel.GetMethodBody().GetILAsByteArray();
        for (int i = 0; i + 4 < code.Length; i++)
        {
            if (code[i] != 0x72 || code[i + 4] != 0x70) continue;
            string text;
            try { text = getModel.Module.ResolveString(BitConverter.ToInt32(code, i + 1)); } catch (ArgumentException) { continue; }
            string model = getModel.Invoke(null, new object[] { text }).ToString();
            if (model == "Unknown") continue;
            List<string> names;
            if (!boards.TryGetValue(model, out names)) boards[model] = names = new List<string>();
            if (!names.Contains(text)) names.Add(text);
        }

        // Chips the library treats alike share one table.
        List<KeyValuePair<string, List<string>>> tables = new List<KeyValuePair<string, List<string>>>();
        foreach (string chipName in Chips)
        {
            string table = Table(lib, ns, lookup, chipName, Enum.Parse(chipType, chipName), makerType, modelType, boards);
            if (table.Length == 0) continue;
            KeyValuePair<string, List<string>> same = tables.FirstOrDefault(t => t.Key == table);
            if (same.Key == null) tables.Add(new KeyValuePair<string, List<string>>(table, new List<string> { chipName }));
            else same.Value.Add(chipName);
        }
        return string.Concat(tables.Select(t => "[" + string.Join(" ", t.Value) + "]\n" + t.Key));
    }

    static string Table(Assembly lib, string ns, MethodInfo lookup, string chipName, object chip, Type makerType, Type modelType,
        SortedDictionary<string, List<string>> boards)
    {
        StringBuilder result = new StringBuilder();
        object unknownMaker = Enum.Parse(makerType, "Unknown"), unknownModel = Enum.Parse(modelType, "Unknown");
        object io = StandIn(lib.GetType(ns + (chipName.StartsWith("IT") ? "Lpc.IT87XX" : "Lpc.Nct677X")), chip);
        for (int index = 0; index < 2; index++)
        {
            string plain = Names(lookup, io, unknownMaker, unknownModel, index);
            string first = index == 0 ? Default : Names(lookup, io, unknownMaker, unknownModel, 0);
            if (plain != first) result.Append(index + "\t*\t*\t" + plain + "\n");
            foreach (object maker in Enum.GetValues(makerType))
            {
                string makerPlain = Names(lookup, io, maker, unknownModel, index);
                if (makerPlain != plain) result.Append(index + "\t" + maker + "\t*\t" + makerPlain + "\n");
                foreach (KeyValuePair<string, List<string>> board in boards)
                {
                    string own = Names(lookup, io, maker, Enum.Parse(modelType, board.Key), index);
                    if (own == makerPlain || (index == 1 && own == Names(lookup, io, maker, Enum.Parse(modelType, board.Key), 0))) continue;
                    foreach (string name in board.Value) result.Append(index + "\t" + maker + "\t" + name + "\t" + own + "\n");
                }
            }
        }
        return result.ToString();
    }

    static readonly string Default = string.Join("|", new string[Slots]);

    static object StandIn(Type type, object chip)
    {
        object io = FormatterServices.GetUninitializedObject(type);
        type.GetField("<Chip>k__BackingField", Any).SetValue(io, chip);
        foreach (string list in new[] { "Fans", "Controls", "Temperatures", "Voltages" })
            type.GetField("<" + list + ">k__BackingField", Any).SetValue(io, new float?[list == "Fans" || list == "Controls" ? Slots : 32]);
        return io;
    }

    // One slot per header: empty = "Fan #N", "-" = not shown, a leading "=" = shown but not adjustable.
    static string Names(MethodInfo lookup, object io, object maker, object model, int index)
    {
        object[] arguments = new object[14];
        arguments[0] = io; arguments[1] = maker; arguments[2] = model; arguments[3] = index;
        lookup.Invoke(null, arguments);
        Dictionary<int, string> fans = Read((IEnumerable)arguments[6]), controls = Read((IEnumerable)arguments[7]);
        string[] slots = new string[Slots];
        for (int i = 0; i < Slots; i++)
        {
            string fan;
            if (!fans.TryGetValue(i, out fan)) { slots[i] = "-"; continue; }
            if (fan == "Fan #" + (i + 1)) fan = "";
            slots[i] = (controls.ContainsKey(i) ? "" : "=") + fan;
        }
        return string.Join("|", slots);
    }

    static Dictionary<int, string> Read(IEnumerable entries)
    {
        Dictionary<int, string> names = new Dictionary<int, string>();
        foreach (object entry in entries)
        {
            Type type = entry.GetType();
            int index = (int)Member(type, entry, "Index");
            if (!names.ContainsKey(index)) names[index] = (string)Member(type, entry, "Name");
        }
        return names;
    }

    static object Member(Type type, object entry, string name)
    {
        PropertyInfo property = type.GetProperty(name, Any);
        return property != null ? property.GetValue(entry, null) : type.GetField(name, Any).GetValue(entry);
    }
}
'@
$heading = @'
# This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
# If a copy of the MPL was not distributed with this file, You can obtain one at http://mozilla.org/MPL/2.0/.
# Copyright (C) LibreHardwareMonitor and Contributors.
# Partial Copyright (C) Michael Moeller <mmoeller@openhardwaremonitor.org> and Contributors.
#
# What each known motherboard calls its fan headers, taken from LibreHardwareMonitorLib 0.9.6 by tools\extract-header-names.ps1.
# [chips the table is for], then: which one of that chip (0 also covers a second one without a row), maker, board (* = any other), a name for each header separated by "|".
# An empty name is "Fan #N", "-" a header the board doesn't have, and a leading "=" one that is only shown.
'@ -replace "`r", ''
$rows = [HeaderNames]::Write((Resolve-Path -LiteralPath $Library).Path)
[IO.File]::WriteAllText($Output, $heading + "`n" + $rows, (New-Object Text.UTF8Encoding($false)))
'{0} lines, headings included' -f ($rows.Split("`n").Count - 1)
