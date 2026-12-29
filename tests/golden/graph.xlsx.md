---
format: xls2llm/v1
source: graph.xlsx
sheets: 2
defined_names: 0
has_vba: false
---

# Workbook: graph.xlsx

## Summary

- Source: `graph.xlsx`
- Sheets: 2
- Defined names: 0
- VBA: none

## Sheet: Graph

- Type: WorkSheet
- Visibility: Visible
- Range: A1:F3

### Grid

```tsv
	A	B	C	D	E	F
1	1	=SUM(A1:A3)	=C2+1	=IF(B2>10,B2,B3)	=SUM(A1:A3)+SUM(B1:B2)	=E1+B3
2	=A1+1	=B1+A3	=C1+1	=D1*2		
3	=A2*2	=B2-A1	=C1			
```

### Formula cells

| Ref | Formula | Cached value |
|---|---|---|
| B1 | `=SUM(A1:A3)` |  |
| C1 | `=C2+1` |  |
| D1 | `=IF(B2>10,B2,B3)` |  |
| E1 | `=SUM(A1:A3)+SUM(B1:B2)` |  |
| F1 | `=E1+B3` |  |
| A2 | `=A1+1` |  |
| B2 | `=B1+A3` |  |
| C2 | `=C1+1` |  |
| D2 | `=D1*2` |  |
| A3 | `=A2*2` |  |
| B3 | `=B2-A1` |  |
| C3 | `=C1` |  |

## Sheet: Other

- Type: WorkSheet
- Visibility: Visible
- Range: A1:A2

### Grid

```tsv
	A
1	=Graph!B2
2	=Graph!C1
```

### Formula cells

| Ref | Formula | Cached value |
|---|---|---|
| A1 | `=Graph!B2` |  |
| A2 | `=Graph!C1` |  |

