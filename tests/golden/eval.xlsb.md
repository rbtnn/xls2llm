---
format: xls2llm/v1
source: eval.xlsb
sheets: 2
defined_names: 4
has_vba: false
---

# Workbook: eval.xlsb

## Summary

- Source: `eval.xlsb`
- Sheets: 2
- Defined names: 4
- VBA: none

## Sheet: Named Ranges

- Type: WorkSheet
- Visibility: Visible
- Range: A1:E8

### Grid

```tsv
	A	B	C	D	E
1	col1	col2	col3		
2	1	=2*A2	=A2*B2		=SUM(col3_)
3	2	=2*A3	=A3*B3		=SUM(col2_)
4	3	=2*A4	=A4*B4		=SUM(col1_)
5	4	=2*A5	=A5*B5		
6	5	=2*A6	=A6*B6		
7	6	=2*A7	=A7*B7	row6	=SLOPE(col1_,col2_)
8					=SLOPE(col1_,col3_)
```

### Formula cells

| Ref | Formula | Cached value |
|---|---|---|
| B2 | `=2*A2` | 2 |
| C2 | `=A2*B2` | 2 |
| E2 | `=SUM(col3_)` | 110 |
| B3 | `=2*A3` | 4 |
| C3 | `=A3*B3` | 8 |
| E3 | `=SUM(col2_)` | #NAME? |
| B4 | `=2*A4` | 6 |
| C4 | `=A4*B4` | 18 |
| E4 | `=SUM(col1_)` | 15 |
| B5 | `=2*A5` | 8 |
| C5 | `=A5*B5` | 32 |
| B6 | `=2*A6` | 10 |
| C6 | `=A6*B6` | 50 |
| B7 | `=2*A7` | 12 |
| C7 | `=A7*B7` | 72 |
| E7 | `=SLOPE(col1_,col2_)` | #NAME? |
| E8 | `=SLOPE(col1_,col3_)` | 0.08021390374331551 |

## Sheet: Cross-Sheet

- Type: WorkSheet
- Visibility: Visible
- Range: A1:F2

### Grid

```tsv
	A	B	C	D	E	F
1	1	2	3	=SUM(EXTERNAL_WB_NAME)	=SUM(EXTERNAL_WB_NAME)	=SUM(EXTERNAL_WB_NAME)
2				=SUM('Named Ranges'!A2:A7)	=SUM(col1_)	
```

### Formula cells

| Ref | Formula | Cached value |
|---|---|---|
| D1 | `=SUM(EXTERNAL_WB_NAME)` | 15 |
| E1 | `=SUM(EXTERNAL_WB_NAME)` | #NAME? |
| F1 | `=SUM(EXTERNAL_WB_NAME)` | 110 |
| D2 | `=SUM('Named Ranges'!A2:A7)` | 21 |
| E2 | `=SUM(col1_)` | 15 |

## Defined Names

| Name | Ref |
|---|---|
| col1_ | `'Named Ranges'!$A$2:$A$6` |
| col2_ | `` |
| col3_ | `'Named Ranges'!$C$2:$C$6` |
| row6_ | `'Named Ranges'!$A$7:$C$7` |

