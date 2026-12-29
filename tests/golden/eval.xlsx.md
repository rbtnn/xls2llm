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
1	1	Hello	=A1+A2	=A1&"x"	=ROUND(1.2345,2)	=IFERROR(1/0,"err")	=DATE(2024,1,15)	=VALUE("123")	=COUNT(A1:A3)	=SUM(A1:A3,10)	10
2	2	World	=SUM(A1:A3)	=2^3	=CONCATENATE(B1," ",B2)	=NA()	=YEAR(G1)	=TRIM("  a   b  ")	=COUNTA(B1:B2)	=SUM(MyRange)	20
3	3		=IF(A1>0,"yes","no")	=50%	=LEFT(B1,2)	=ISNUMBER(A1)	=MONTH(G1)	=UPPER("abc")	=AVERAGE(A1:A3)	=Other!A1+Data!A2	30
4					=LEN(B1)	=TEXT(1234.5,"#,##0.00")	=DAY(G1)	=MID("abcdef",2,3)	=MIN(A1:A3)	='Other'!A1	
5								=RIGHT("abc",2)	=MAX(A1:A3)	=IF(0,"a","b")	
6								=MOD(7,3)	=AND(A1>0,A2>0)		
7								=ABS(-3)	=OR(A1<0,A2>0)		
8								=POWER(2,3)	=NOT(A1>0)		
9								=SQRT(9)	=ISBLANK(Z99)		
10									=ISERROR(1/0)		
11									=ISNA(NA())		
```

### Formula cells

| Ref | Formula | Cached value |
|---|---|---|
| C1 | `=A1+A2` |  |
| D1 | `=A1&"x"` |  |
| E1 | `=ROUND(1.2345,2)` |  |
| F1 | `=IFERROR(1/0,"err")` |  |
| G1 | `=DATE(2024,1,15)` |  |
| H1 | `=VALUE("123")` |  |
| I1 | `=COUNT(A1:A3)` |  |
| J1 | `=SUM(A1:A3,10)` |  |
| C2 | `=SUM(A1:A3)` |  |
| D2 | `=2^3` |  |
| E2 | `=CONCATENATE(B1," ",B2)` |  |
| F2 | `=NA()` |  |
| G2 | `=YEAR(G1)` |  |
| H2 | `=TRIM("  a   b  ")` |  |
| I2 | `=COUNTA(B1:B2)` |  |
| J2 | `=SUM(MyRange)` |  |
| C3 | `=IF(A1>0,"yes","no")` |  |
| D3 | `=50%` |  |
| E3 | `=LEFT(B1,2)` |  |
| F3 | `=ISNUMBER(A1)` |  |
| G3 | `=MONTH(G1)` |  |
| H3 | `=UPPER("abc")` |  |
| I3 | `=AVERAGE(A1:A3)` |  |
| J3 | `=Other!A1+Data!A2` |  |
| E4 | `=LEN(B1)` |  |
| F4 | `=TEXT(1234.5,"#,##0.00")` |  |
| G4 | `=DAY(G1)` |  |
| H4 | `=MID("abcdef",2,3)` |  |
| I4 | `=MIN(A1:A3)` |  |
| J4 | `='Other'!A1` |  |
| H5 | `=RIGHT("abc",2)` |  |
| I5 | `=MAX(A1:A3)` |  |
| J5 | `=IF(0,"a","b")` |  |
| H6 | `=MOD(7,3)` |  |
| I6 | `=AND(A1>0,A2>0)` |  |
| H7 | `=ABS(-3)` |  |
| I7 | `=OR(A1<0,A2>0)` |  |
| H8 | `=POWER(2,3)` |  |
| I8 | `=NOT(A1>0)` |  |
| H9 | `=SQRT(9)` |  |
| I9 | `=ISBLANK(Z99)` |  |
| I10 | `=ISERROR(1/0)` |  |
| I11 | `=ISNA(NA())` |  |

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

