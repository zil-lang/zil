import model;

pub fn marker(value:model.Mark!model.Error)->model.Mark!model.Error
     => value;

pub fn buffer(value:Vec<u8>!model.Error)->Vec<u8>!model.Error
     => value;

pub fn store(value:Vec<model.Item>!model.Error)->Vec<model.Item>!model.Error
     => value;
