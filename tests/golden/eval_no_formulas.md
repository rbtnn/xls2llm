---
format: xls2llm/v1
source: eval.xlsx
sheets: 2
defined_names: 2
has_vba: false
---

# Workbook: eval.xlsx

## Summary

- Source: `eval.xlsx`
- Sheets: 2
- Defined names: 2
- VBA: none

## Sheet: Data

- Type: WorkSheet
- Visibility: Visible
- Range: A1:K11

### Grid

```tsv
	A	B	C	D	E	F	G	H	I	J	K
1	1	Hello									10
2	2	World									20
3	3										30
4											
5											
6											
7											
8											
9											
10											
11											
```

## Sheet: Other

- Type: WorkSheet
- Visibility: Visible
- Range: A1:A2

### Grid

```tsv
	A
1	10
2	20
```

## Defined Names

| Name | Ref |
|---|---|
| MyRange | `Data!$A$1:$A$3` |
| OtherVal | `Other!$A$1` |

