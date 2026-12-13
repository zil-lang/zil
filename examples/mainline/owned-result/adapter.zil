import model;

pub fn marker(give value:model.Mark!model.Error)->model.Mark!model.Error
    contract { result(give) } => value

pub fn buffer(give value:ByteBuffer!model.Error)->ByteBuffer!model.Error
    contract { result(give) } => value

pub fn store(give value:Store<model.Item>!model.Error)->Store<model.Item>!model.Error
    contract { result(give) } => value
