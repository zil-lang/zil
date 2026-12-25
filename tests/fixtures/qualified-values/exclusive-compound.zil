struct View<@a>{value:i32~a,}
fn identity<T>(value:T)->T{return value;}
fn update<@a,@b>(first:i32~a,second:i32~b){
 let pair=identity::<(View<@a>,View<@b>)>((View::<@a>{value:first},View::<@b>{value:second}));
 var (left,right)=pair;
 left.value.*+=1;
 right.value.*+=2;
}
fn main()->i32{var left:i32=20;var right:i32=19;update(left~,right~);return left+right-42;}
