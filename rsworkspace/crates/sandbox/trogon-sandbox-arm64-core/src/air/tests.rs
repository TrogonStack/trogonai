use super::*;

#[test]
fn boolean_null_remains_typed_and_is_not_a_metadata_integer() -> Result<(), AirError> {
    let block = Block {
        id: 11,
        records: vec![
            Record {
                code: 1,
                fields: vec![0],
                blob: vec![],
            },
            Record {
                code: 2,
                fields: vec![],
                blob: vec![],
            },
        ],
        children: vec![],
    };
    let mut values = Vec::new();
    constants(&block, &[Type::Int(1)], &mut values)?;
    assert!(matches!(values.as_slice(), [Value::Boolean(false)]));
    assert_eq!(metadata_integers(&values), [None]);
    Ok(())
}
